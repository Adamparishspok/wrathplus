//! Marched fog with sun shafts: a real fog volume for the Classic frame, drawn as three full-screen
//! passes between the world and the FFXGlow combine ([`crate::ffx_glow`]).
//!
//! 1. March, at half resolution: for each pixel, step along the view ray to the scene depth and
//!    add up fog density (height falloff times a drifting 3D noise, so banks lie low and move)
//!    and the light it sends to the camera. Each step samples the sun's cascaded shadow map (the
//!    Plus shadow sun, a Bevy `DirectionalLight`), so trees, cliffs and buildings cut shafts into
//!    the lit fog, also from a sun outside the picture.
//! 2. Resolve, at half resolution: blend the new march into last frame's result (re-projected with
//!    last frame's camera, clamped to the new neighbourhood), so the per-frame step jitter
//!    averages out instead of showing as grain.
//! 3. Composite, at full resolution: a depth-aware upsample blended over the frame as
//!    `scene * left + light`.
//!
//! Off unless the world camera carries [`FogMarch`]; the app decides where (`mmo-bevy-lab` turns
//! it on for its own map). The pass reads the main pass's depth texture, so the camera's depth
//! texture gains `TEXTURE_BINDING` while the component is present. With no shadow-casting sun in
//! the view the fog is marched unshadowed. Shader: `shaders/fog_march.wesl`.

use bevy::core_pipeline::{Core3d, Core3dSystems};
use bevy::core_pipeline::FullscreenShader;
use bevy::ecs::query::QueryItem;
use bevy::pbr::{
    GpuLights, LightMeta, ShadowSamplers, ViewLightsUniformOffset, ViewShadowBindings,
    MAX_CASCADES_PER_LIGHT, MAX_DIRECTIONAL_LIGHTS,
};
use bevy::prelude::*;
use crate::view_pass::{view_pass, NodeRunError, ViewPass};
use bevy::render::diagnostic::RecordDiagnostics;
use bevy::render::extract_component::{ExtractComponent, ExtractComponentPlugin};
use bevy::render::render_resource::binding_types::{
    sampler, texture_2d, texture_2d_array, texture_3d, texture_depth_2d,
    texture_depth_2d_multisampled, uniform_buffer, uniform_buffer_sized,
};
use bevy::render::render_resource::*;
use bevy::render::renderer::{RenderContext, RenderDevice, RenderQueue};
use bevy::render::texture::{CachedTexture, TextureCache};
use bevy::render::view::{
    ExtractedView, Msaa, ViewDepthStencilTexture, ViewTarget, ViewUniform, ViewUniformOffset, ViewUniforms,
};
use bevy::render::{Render, RenderApp, RenderStartup, RenderSystems};
use bevy::shader::ShaderDefVal;

/// The fog volume on a camera. Colours are raw gamma values, as the Classic world shaders output.
#[derive(Component, Clone, Copy, Debug, PartialEq, ExtractComponent)]
#[extract_app(bevy::render::RenderApp)]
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
    /// The march target is 1 / `scale` of the view's size each way: 2 half, 4 quarter (1..=4).
    pub scale: u32,
    /// How strongly the fog scatters forward (0 even, toward 1 a tight glow round the sun).
    pub forward: f32,
    /// Share of the body colour that shows without sun (0 the fog is black in shadow, 1 no shafts).
    pub ambient: f32,
    /// The most the fog may hide of the scene (0..1).
    pub max_opacity: f32,
    /// Ground mist: a thin layer lying at `base_y`, in `mist_color` (whiter than the haze). Density
    /// per yard at the base, 0 for none.
    pub mist_density: f32,
    /// The mist falls by e every `1 / mist_falloff` yd above the base (0.25 = a 4 yd layer).
    pub mist_falloff: f32,
    /// Noise cells per yard for the mist's patches, and how broken it is (0 a sheet, 1 patches).
    pub mist_scale: f32,
    pub mist_patches: f32,
    pub mist_color: [f32; 3],
    /// Spray volumes, as at a waterfall's foot: centre (world) and radius in yards; at most 4.
    pub spray: [Vec4; MAX_SPRAY],
    pub spray_count: u32,
    /// Spray density per yard at a volume's centre.
    pub spray_density: f32,
    /// Lamps that glow in the fog: xyz world position, w strength (0 off); at most 16, nearest first.
    pub lamps: [Vec4; MAX_LAMPS],
    pub lamp_count: u32,
    /// The colour of that glow.
    pub lamp_color: [f32; 3],
    /// Screen-space ambient occlusion over the finished frame, 0 off, 1 full (round 4).
    pub ao: f32,
    /// The occlusion's world radius in yards (1.4 as tuned in round 4) and its gain (2.4); lab LAB_LIGHT2 widens both.
    pub ao_radius: f32,
    pub ao_gain: f32,
    /// Rain 0..1: streak sheets over the distance (round 4).
    pub rain: f32,
    /// LAB_LIGHT2 aerial perspective: the cool haze colour, its strength (0 off), extinction per yard and start distance (yd).
    pub aerial: [f32; 4],
    pub aerial_ext: f32,
    pub aerial_start: f32,
    /// LAB_LIGHT2 wet world: the sky colour the wet ground mirrors and the wetness 0..1 (0 dry).
    pub wet_sky: [f32; 3],
    pub wet: f32,
    /// LAB_RAINFX2 (the rain look, round 2): 0 off, 1 on. Wet stone and walls darker, more and sharper puddles mirroring the sky,
    /// warm lantern streaks on wet ground, bolder near streaks. Needs `wet` > 0.
    pub wet2: f32,
    pub debug: FogMarchDebug,
}

pub const MAX_SPRAY: usize = 4;
pub const MAX_LAMPS: usize = 16;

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
            scale: 2,
            forward: 0.6,
            ambient: 0.5,
            max_opacity: 0.85,
            mist_density: 0.0,
            mist_falloff: 0.25,
            mist_scale: 1.0 / 45.0,
            mist_patches: 0.7,
            mist_color: [0.85, 0.88, 0.9],
            spray: [Vec4::ZERO; MAX_SPRAY],
            spray_count: 0,
            spray_density: 0.0,
            lamps: [Vec4::ZERO; MAX_LAMPS],
            lamp_count: 0,
            lamp_color: [1.0, 0.72, 0.38],
            ao: 0.0,
            ao_radius: 1.4,
            ao_gain: 2.4,
            rain: 0.0,
            aerial: [0.0; 4],
            aerial_ext: 0.004,
            aerial_start: 60.0,
            wet_sky: [0.5, 0.55, 0.62],
            wet: 0.0,
            wet2: 0.0,
            debug: FogMarchDebug::Off,
        }
    }
}

impl FogMarch {
    fn uniform(&self, jitter: f32, blend: f32, prev_clip_from_world: Mat4) -> [f32; UNIFORM_FLOATS] {
        let debug = match self.debug {
            FogMarchDebug::Off => 0.0,
            FogMarchDebug::Depth => 1.0,
            FogMarchDebug::SunVisibility => 2.0,
            FogMarchDebug::FogOnly => 3.0,
        };
        let [r, g, b] = self.color;
        let [sr, sg, sb] = self.sun_color;
        let head = [
            r, g, b, self.density.max(0.0),
            sr, sg, sb, self.shafts.max(0.0),
            self.base_y, self.falloff.max(0.0), self.range.max(1.0), self.banks.clamp(0.0, 1.0),
            self.drift.x, self.drift.y, self.drift.z, self.noise_scale,
            self.steps.clamp(4, 64) as f32, debug, self.forward.clamp(0.0, 0.95), self.ceiling.max(1.0),
            jitter, self.ambient.clamp(0.0, 1.0), self.max_opacity.clamp(0.0, 1.0), blend,
        ];
        let [mr, mg, mb] = self.mist_color;
        let mist = [
            self.mist_density.max(0.0), self.mist_falloff.max(0.01), self.mist_scale, self.mist_patches.clamp(0.0, 1.0),
            mr, mg, mb, self.ao.clamp(0.0, 1.0),
            self.spray_count.min(MAX_SPRAY as u32) as f32, self.spray_density.max(0.0), self.scale.clamp(1, 4) as f32, self.rain.clamp(0.0, 1.0),
        ];
        let mut out = [0.0; UNIFORM_FLOATS];
        out[..24].copy_from_slice(&head);
        out[24..36].copy_from_slice(&mist);
        for (i, volume) in self.spray.iter().enumerate() {
            out[36 + i * 4..40 + i * 4].copy_from_slice(&volume.to_array());
        }
        out[52..68].copy_from_slice(&prev_clip_from_world.to_cols_array());
        let [lr, lg, lb] = self.lamp_color;
        out[68..72].copy_from_slice(&[lr, lg, lb, self.lamp_count.min(MAX_LAMPS as u32) as f32]);
        for (i, lamp) in self.lamps.iter().enumerate() {
            out[72 + i * 4..76 + i * 4].copy_from_slice(&lamp.to_array());
        }
        let ao_at = 72 + 4 * MAX_LAMPS;
        out[ao_at..ao_at + 4].copy_from_slice(&[self.ao_radius.clamp(0.3, 6.0), self.ao_gain.clamp(0.0, 8.0), self.aerial_ext.max(0.0), self.aerial_start.max(0.0)]);
        out[ao_at + 4..ao_at + 8].copy_from_slice(&[self.aerial[0], self.aerial[1], self.aerial[2], self.aerial[3].clamp(0.0, 1.0)]);
        out[ao_at + 8..ao_at + 12].copy_from_slice(&[self.wet_sky[0], self.wet_sky[1], self.wet_sky[2], self.wet.clamp(0.0, 1.0)]);
        // l2c.y = 1 on the linear HDR frame: the composite decodes its gamma light before it lands on the linear scene.
        let lin = if crate::modern_lighting::linear_frame() { 1.0 } else { 0.0 };
        out[ao_at + 12..ao_at + 16].copy_from_slice(&[self.wet2.clamp(0.0, 1.0), lin, 0.0, 0.0]);
        out
    }
}

const UNIFORM_FLOATS: usize = 24 + 12 + 4 * MAX_SPRAY + 16 + 4 + 4 * MAX_LAMPS + 4 + 12;
const UNIFORM_BYTES: u64 = UNIFORM_FLOATS as u64 * 4;
/// The new frame's share of the temporal blend: about eight frames of memory.
const TEMPORAL_BLEND: f32 = 0.12;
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

#[derive(Debug, Hash, PartialEq, Eq, Clone)]
struct FogMarchLabel;

#[derive(Resource)]
struct FogMarchPipelines {
    shader: Handle<Shader>,
    fullscreen: FullscreenShader,
    noise_view: TextureView,
    noise_sampler: Sampler,
    history_sampler: Sampler,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Stage {
    March,
    Resolve,
    /// Into the view's main texture, in its format.
    Composite(TextureFormat),
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct FogMarchKey {
    /// The scene depth is multisampled.
    multisampled: bool,
    stage: Stage,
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
    match key.stage {
        Stage::March => BindGroupLayoutDescriptor::new(
            "fog_march_layout",
            &BindGroupLayoutEntries::sequential(ShaderStages::FRAGMENT, shared),
        ),
        Stage::Resolve => BindGroupLayoutDescriptor::new(
            "fog_march_resolve_layout",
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
                    texture_2d(TextureSampleType::Float { filterable: true }),
                    texture_2d(TextureSampleType::Float { filterable: true }),
                    sampler(SamplerBindingType::Filtering),
                ),
            ),
        ),
        Stage::Composite(_) => BindGroupLayoutDescriptor::new(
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
                    texture_2d(TextureSampleType::Float { filterable: true }),
                ),
            ),
        ),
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
        let (label, entry, format, blend) = match key.stage {
            Stage::Composite(format) => {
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
            Stage::March => {
                defs.push("MARCH".into());
                ("fog_march", "fs_march", MARCH_FORMAT, None)
            }
            Stage::Resolve => {
                defs.push("RESOLVE".into());
                ("fog_march_resolve", "fs_resolve", MARCH_FORMAT, None)
            }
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
            constants: Vec::new(),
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
    let history_sampler = render_device.create_sampler(&SamplerDescriptor {
        label: Some("fog_march_history"),
        min_filter: FilterMode::Linear,
        mag_filter: FilterMode::Linear,
        ..default()
    });
    commands.insert_resource(FogMarchPipelines {
        history_sampler,
        shader: asset_server.load("embedded://wrathplus_world/shaders/fog_march.wesl"),
        fullscreen: fullscreen.clone(),
        noise_view: noise.create_view(&TextureViewDescriptor::default()),
        noise_sampler,
    });
}

/// One view's half-resolution targets, its parameter buffer and its pipelines.
#[derive(Component)]
struct FogMarchView {
    /// This frame's march.
    raw: CachedTexture,
    /// The resolved fog, this frame's and last frame's by turns: `history[frame % 2]` is written.
    history: [TextureView; 2],
    size: Extent3d,
    frame: u32,
    /// Last frame's `clip_from_world`; `None` until one frame has been resolved.
    prev_clip_from_world: Option<Mat4>,
    params: Buffer,
    key: FogMarchKey,
    march: CachedRenderPipelineId,
    resolve: CachedRenderPipelineId,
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
    mut views: Query<(Entity, &ViewTarget, &ExtractedView, &FogMarch, &Msaa, Option<&mut FogMarchView>)>,
) {
    for (entity, target, view, fog, msaa, existing) in &mut views {
        let full = target.main_texture().size();
        let size = Extent3d {
            width: full.width.div_ceil(fog.scale.clamp(1, 4)).max(1),
            height: full.height.div_ceil(fog.scale.clamp(1, 4)).max(1),
            depth_or_array_layers: 1,
        };
        let descriptor = |label| TextureDescriptor {
            label: Some(label),
            size,
            mip_level_count: 1,
            sample_count: 1,
            dimension: TextureDimension::D2,
            format: MARCH_FORMAT,
            usage: TextureUsages::RENDER_ATTACHMENT | TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        };
        let raw = texture_cache.get(&render_device, descriptor("fog_march_raw"));
        let key = FogMarchKey {
            multisampled: msaa.samples() > 1,
            stage: Stage::Composite(target.main_texture_format()),
        };
        let clip_from_world = view.clip_from_view * Mat4::from(view.world_from_view.affine()).inverse();
        if let Some(mut state) = existing {
            if state.key == key && state.size == size {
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
                    bytemuck::cast_slice(&fog.uniform(jitter, blend, before)),
                );
                state.prev_clip_from_world = Some(clip_from_world);
                state.raw = raw;
                continue;
            }
        }
        let params = render_device.create_buffer(&BufferDescriptor {
            label: Some("fog_march_params"),
            size: UNIFORM_BYTES,
            usage: BufferUsages::UNIFORM | BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        render_queue.write_buffer(
            &params,
            0,
            bytemuck::cast_slice(&fog.uniform(0.0, 1.0, clip_from_world)),
        );
        // Kept by this view, not the per-frame cache: last frame's fog must still be there.
        let history = ["fog_march_history_a", "fog_march_history_b"].map(|label| {
            render_device
                .create_texture(&descriptor(label))
                .create_view(&TextureViewDescriptor::default())
        });
        let mut stage = |stage| specialized.specialize(&pipeline_cache, &pipelines, FogMarchKey { stage, ..key });
        commands.entity(entity).insert(FogMarchView {
            raw,
            history,
            size,
            frame: 0,
            prev_clip_from_world: None,
            params,
            key,
            march: stage(Stage::March),
            resolve: stage(Stage::Resolve),
            composite: stage(key.stage),
        });
    }
}

#[derive(Default)]
struct FogMarchNode;

impl ViewPass for FogMarchNode {
    type ViewQuery = (
        &'static ViewTarget,
        &'static ViewDepthStencilTexture,
        &'static ViewUniformOffset,
        &'static ViewLightsUniformOffset,
        &'static ViewShadowBindings,
        &'static FogMarchView,
    );

    fn run(
        render_context: &mut RenderContext<'_, '_>,
        _view_entity: Entity,
        (target, depth, view_offset, lights_offset, shadows, fog): QueryItem<'_, '_, Self::ViewQuery>,
        world: &World,
    ) -> Result<(), NodeRunError> {
        let pipelines = world.resource::<FogMarchPipelines>();
        let pipeline_cache = world.resource::<PipelineCache>();
        let (Some(march), Some(resolve), Some(composite)) = (
            pipeline_cache.get_render_pipeline(fog.march),
            pipeline_cache.get_render_pipeline(fog.resolve),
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
        if !depth.texture().usage().contains(TextureUsages::TEXTURE_BINDING) {
            return Ok(());
        }
        let samplers = world.resource::<ShadowSamplers>();
        let depth_view = depth.texture().create_view(&TextureViewDescriptor {
            aspect: TextureAspect::DepthOnly,
            ..default()
        });
        let render_device = render_context.render_device().clone();
        let diagnostics = render_context.diagnostic_recorder();
        let diagnostics = diagnostics.as_deref();
        let offsets = [view_offset.offset, lights_offset.offset];

        let march_key = FogMarchKey {
            stage: Stage::March,
            ..fog.key
        };
        let resolve_key = FogMarchKey {
            stage: Stage::Resolve,
            ..fog.key
        };
        let (now, before) = if fog.frame % 2 == 0 {
            (&fog.history[0], &fog.history[1])
        } else {
            (&fog.history[1], &fog.history[0])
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
                        view: &fog.raw.default_view,
                        depth_slice: None,
                        resolve_target: None,
                        ops: Operations::default(),
                    })],
                    depth_stencil_attachment: None,
                    timestamp_writes: None,
                    occlusion_query_set: None,
                    multiview_mask: None,
                });
            let span = diagnostics.pass_span(&mut pass, "fog_march");
            pass.set_pipeline(march);
            pass.set_bind_group(0, &march_bind, &offsets);
            pass.draw(0..3, 0..1);
            span.end(&mut pass);
        }

        let resolve_bind = render_device.create_bind_group(
            "fog_march_resolve",
            &pipeline_cache.get_bind_group_layout(&layout(resolve_key)),
            &BindGroupEntries::sequential((
                view_binding.clone(),
                lights_binding.clone(),
                &shadows.directional_light_depth_texture_view,
                &samplers.directional_light_comparison_sampler,
                &depth_view,
                fog.params.as_entire_binding(),
                &pipelines.noise_view,
                &pipelines.noise_sampler,
                &fog.raw.default_view,
                before,
                &pipelines.history_sampler,
            )),
        );
        {
            let mut pass = render_context
                .command_encoder()
                .begin_render_pass(&RenderPassDescriptor {
                    label: Some("fog_march_resolve"),
                    color_attachments: &[Some(RenderPassColorAttachment {
                        view: now,
                        depth_slice: None,
                        resolve_target: None,
                        ops: Operations::default(),
                    })],
                    depth_stencil_attachment: None,
                    timestamp_writes: None,
                    occlusion_query_set: None,
                    multiview_mask: None,
                });
            let span = diagnostics.pass_span(&mut pass, "fog_march_resolve");
            pass.set_pipeline(resolve);
            pass.set_bind_group(0, &resolve_bind, &offsets);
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
                now,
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
                multiview_mask: None,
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
            .add_systems(
                Core3d,
                view_pass::<FogMarchNode>
                    .after(Core3dSystems::MainPass)
                    .before(crate::ffx_glow::FfxGlowSet),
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
        assert_eq!(FogMarch::default().uniform(0.0, 1.0, Mat4::IDENTITY).len() as u64 * 4, UNIFORM_BYTES);
    }
}
