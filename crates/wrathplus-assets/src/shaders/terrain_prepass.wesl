// Terrain's camera-prepass fragment (depth, normals, motion vectors). The vertex stage is Bevy's
// default prepass vertex: terrain's forward vertex uses the same `mesh_position_local_to_world`
// and `position_world_to_clip`, so both passes land on the same depth. What the default prepass
// lacks is the forward fragment's far-clip wall: past `fog_params.w` the visible terrain is
// discarded, so its prepass depth must be too, or it hides the WDL band behind it.
//
// `TerrainExtension::specialize` installs this stage on camera prepass pipelines only (a
// perspective view; the one shadow-casting light is the ortho sun), adding it even for a
// depth-only prepass, where Bevy would otherwise run no fragment at all.

import bevy_pbr::prepass::io::VertexOutput;
import bevy_pbr::render::mesh_view_bindings::view;
@if(PREPASS_FRAGMENT) import bevy_pbr::prepass::io::FragmentOutput;
@if(MOTION_VECTOR_PREPASS) import bevy_pbr::render::pbr_prepass_functions::calculate_motion_vector;

// The head of terrain.wesl's `WowLight` (binding 90), up to the row this stage reads.
struct WowLightHead {
    light_ambient: vec4<f32>,
    light_diffuse: vec4<f32>,
    light_sun: vec4<f32>,
    light_spec: vec4<f32>,
    fog_color: vec4<f32>,
    fog_params: vec4<f32>, // w = farclip wall (0 = off)
}
@group(constants::MATERIAL_BIND_GROUP) @binding(90) var<storage, read> wow_light: WowLightHead;

fn far_wall(world_position: vec4<f32>) {
    if (wow_light.fog_params.w > 0.0) {
        let clip_z = -(view.view_from_world * vec4<f32>(world_position.xyz, 1.0)).z;
        if (clip_z > wow_light.fog_params.w) {
            discard;
        }
    }
}

@if(PREPASS_FRAGMENT)
@fragment
fn fragment(in: VertexOutput) -> FragmentOutput {
    @if(WOW_TERRAIN_CAMERA) far_wall(in.world_position);
    var out: FragmentOutput;
    @if(UNCLIPPED_DEPTH_ORTHO_EMULATION) out.frag_depth = in.unclipped_depth;
    @if(NORMAL_PREPASS) out.normal = vec4<f32>(normalize(in.world_normal) * 0.5 + vec3<f32>(0.5), 1.0);
    @if(MOTION_VECTOR_PREPASS) out.motion_vector = calculate_motion_vector(in.world_position, in.previous_world_position);
    return out;
}

@if(!PREPASS_FRAGMENT)
@fragment
fn fragment(in: VertexOutput) {
    @if(WOW_TERRAIN_CAMERA) far_wall(in.world_position);
}
