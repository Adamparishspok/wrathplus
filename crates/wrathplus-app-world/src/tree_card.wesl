// Tree impostor cards (custom_gltf/tree_lod.rs): the standard PBR fragment plus a dithered distance fade-in. Each card
// vertex carries (fade start, fade end) in UV_1, in yards from the camera: nothing is drawn nearer than the start (the
// real model stands there), all of it past the end, and an interleaved-gradient dither between, so the card crossfades
// in over the model's last yards instead of popping.

import bevy_pbr::render::pbr_fragment::pbr_input_from_standard_material;
import bevy_pbr::render::pbr_functions::alpha_discard;
import bevy_pbr::render::pbr_functions::apply_pbr_lighting;
import bevy_pbr::render::pbr_functions::main_pass_post_lighting_processing;
import bevy_pbr::render::forward_io::VertexOutput;
import bevy_pbr::render::forward_io::FragmentOutput;
import bevy_pbr::render::mesh_view_bindings::view;

@fragment
fn fragment(in: VertexOutput, @builtin(front_facing) is_front: bool) -> FragmentOutput {
    var pbr_input = pbr_input_from_standard_material(in, is_front);
    pbr_input.material.base_color = alpha_discard(pbr_input.material.flags, pbr_input.material.alpha_cutoff, pbr_input.material.base_color);

    let d = distance(in.world_position.xyz, view.world_position.xyz);
    let f = clamp((d - in.uv_b.x) / max(in.uv_b.y - in.uv_b.x, 0.001), 0.0, 1.0);
    let n = fract(52.9829189 * fract(dot(in.position.xy, vec2<f32>(0.06711056, 0.00583715))));
    if f <= n {
        discard;
    }

    var out: FragmentOutput;
    out.color = apply_pbr_lighting(pbr_input);
    out.color = main_pass_post_lighting_processing(pbr_input, out.color);
    return out;
}
