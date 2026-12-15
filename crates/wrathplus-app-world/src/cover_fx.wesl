// Ground cover (custom_gltf/cover_fx.rs): the standard PBR material with its own vertex stage. Each merged tuft vertex carries
// in UV_1 (packed tuft root x/z in the mesh's space, height above the tuft root in yards). The vertex stage sways with the
// wind and is pushed away from nearby units (and springs back with a damped wobble once they leave), scaled by that height
// so the roots stay put. The fragment stage is the stock one (alpha mask, fog, lighting) plus a contact darkening at the
// tuft base from the same height (Classic has no shadow map, so this is the tuft's only self-shade).

import bevy_pbr::render::mesh_functions;
import bevy_pbr::render::forward_io::Vertex;
import bevy_pbr::render::forward_io::VertexOutput;
import bevy_pbr::render::forward_io::FragmentOutput;
import bevy_pbr::render::pbr_fragment::pbr_input_from_standard_material;
import bevy_pbr::render::pbr_functions::alpha_discard;
import bevy_pbr::render::pbr_functions::apply_pbr_lighting;
import bevy_pbr::render::pbr_functions::main_pass_post_lighting_processing;
import bevy_pbr::render::view_transformations::position_world_to_clip;
import bevy_pbr::render::mesh_view_bindings::globals;
import bevy_pbr::render::mesh_view_bindings::view;
import bevy_pbr::render::mesh_view_bindings::lights;

struct CoverPush {
    // xyz = unit position (world), w = age in seconds since it left (negative = still there)
    units: array<vec4<f32>, 16>,
    // x = effects on (0/1), y = sway amplitude (yd), z = push radius (yd), w = live slot count
    params: vec4<f32>,
}
@group(constants::MATERIAL_BIND_GROUP) @binding(100) var<uniform> cover: CoverPush;

@vertex
fn vertex(vertex_no_morph: Vertex) -> VertexOutput {
    var out: VertexOutput;
    let world_from_local = mesh_functions::get_world_from_local(vertex_no_morph.instance_index);
    var wp = mesh_functions::mesh_position_local_to_world(world_from_local, vec4<f32>(vertex_no_morph.position, 1.0));

    @if(VERTEX_UVS_B) if cover.params.x > 0.5 {
        let packed = vertex_no_morph.uv_b.x;
        let h = vertex_no_morph.uv_b.y;
        let qx = floor(packed / 4096.0);
        let qz = packed - qx * 4096.0;
        let root_local = vec3<f32>(qx / 42.0 - 48.0, vertex_no_morph.position.y - h, qz / 42.0 - 48.0);
        let root = (world_from_local * vec4<f32>(root_local, 1.0)).xyz;
        // Field grass (vertex alpha 0, grass_field.rs): short blades, so the sway and push scale over 0.45 yd, not 1 yd,
        // and each blade shrinks into its root toward the fade distance in UV_0.x.
        var h_full = 1.0;
        @if(VERTEX_COLORS && VERTEX_UVS_A) if vertex_no_morph.color.a < 0.5 {
            h_full = 0.45;
            let fade_d = vertex_no_morph.uv.x;
            let keep = 1.0 - smoothstep(fade_d * 0.65, fade_d, length(root - view.world_position.xyz));
            wp = vec4<f32>(root + (wp.xyz - root) * keep, wp.w);
        }
        let hn = clamp(h / h_full, 0.0, 1.0);
        let hn2 = hn * sqrt(hn); // height^1.5: tip push ~0.35 yd on a 1 yd tuft
        var off = vec3<f32>(0.0);
        // wind: a slow gust field plus a quicker flutter, tips only
        let t = globals.time;
        let gust = sin(t * 1.6 + root.x * 0.21 + root.z * 0.17) * 0.6 + sin(t * 2.7 + root.x * 0.47 - root.z * 0.39) * 0.4;
        off.x += gust * cover.params.y * hn2 * 1.0;
        off.z += gust * cover.params.y * hn2 * 0.55;
        // units
        let r = cover.params.z;
        let n = i32(cover.params.w);
        for (var i = 0; i < n; i++) {
            let u = cover.units[i];
            var d = root.xz - u.xz;
            let dist = length(d);
            if dist < r {
                let dy = abs(root.y - u.y);
                if dy < 3.0 {
                    if dist < 0.05 {
                        let a = root.x * 12.9898 + root.z * 78.233;
                        d = vec2<f32>(cos(a), sin(a));
                    } else {
                        d = d / dist;
                    }
                    var s = 1.0 - dist / r;
                    s = s * s * (3.0 - 2.0 * s);
                    var amp = 1.0;
                    if u.w >= 0.0 {
                        amp = exp(-3.2 * u.w) * cos(u.w * 12.0);
                    }
                    let k = s * amp * (1.0 - smoothstep(1.8, 3.0, dy));
                    let push = k * 0.2 * hn2;
                    off.x += d.x * push;
                    off.z += d.y * push;
                    off.y -= abs(push) * 0.3;
                }
            }
        }
        wp = vec4<f32>(wp.xyz + off, wp.w);
    }

    @if(VERTEX_NORMALS) out.world_normal = mesh_functions::mesh_normal_local_to_world(vertex_no_morph.normal, vertex_no_morph.instance_index);
    out.world_position = wp;
    out.position = position_world_to_clip(wp.xyz);
    @if(VERTEX_UVS_A) out.uv = vertex_no_morph.uv;
    @if(VERTEX_UVS_B) out.uv_b = vertex_no_morph.uv_b;
    @if(VERTEX_TANGENTS) out.world_tangent = mesh_functions::mesh_tangent_local_to_world(world_from_local, vertex_no_morph.tangent, vertex_no_morph.instance_index);
    @if(VERTEX_COLORS) out.color = vertex_no_morph.color;
    @if(VERTEX_OUTPUT_INSTANCE_INDEX) out.instance_index = vertex_no_morph.instance_index;
    @if(VISIBILITY_RANGE_DITHER) out.visibility_range_dither = mesh_functions::get_visibility_range_dither_level(vertex_no_morph.instance_index, world_from_local[3]);
    return out;
}

// The terrain shader's slow ground noise (terrain.wgsl `tp_noise`, same constants): the cover reads the same banks and
// warm/cool drift as the ground under it, so a tuft does not glare against dull soil or hide in a lush patch.
fn tp_hash(c: vec2<f32>) -> f32 {
    return fract(sin(dot(c, vec2<f32>(127.1, 311.7))) * 43758.5453);
}
fn tp_noise(x: vec2<f32>) -> f32 {
    let i = floor(x);
    let f = fract(x);
    let u = f * f * (3.0 - 2.0 * f);
    return mix(mix(tp_hash(i), tp_hash(i + vec2<f32>(1.0, 0.0)), u.x),
               mix(tp_hash(i + vec2<f32>(0.0, 1.0)), tp_hash(i + vec2<f32>(1.0, 1.0)), u.x), u.y);
}

// Contact shade: the lowest ~0.45 yd of every tuft darkens toward the root (x0.5 at the root), like grass in its own shadow.
@fragment
fn fragment(in: VertexOutput, @builtin(front_facing) is_front: bool) -> FragmentOutput {
    var pbr_input = pbr_input_from_standard_material(in, is_front);
    pbr_input.material.base_color = alpha_discard(pbr_input.material.flags, pbr_input.material.alpha_cutoff, pbr_input.material.base_color);
    @if(VERTEX_UVS_B) let ao = mix(0.5, 1.0, smoothstep(0.0, 0.45, in.uv_b.y));
    // Per-clump variation (the packed tuft root is the clump's identity): grass and flowers lose about a third of their
    // saturation (the lime read as neon beside everything else), and each clump leans a little warmer or cooler and
    // lighter or darker, so a field is not one repeated green.
    @if(VERTEX_UVS_B) let id = fract(sin(in.uv_b.x * 12.9898) * 43758.5453);
    @if(VERTEX_UVS_B) let id2 = fract(sin(in.uv_b.x * 78.233 + 1.7) * 24634.6345);
    @if(VERTEX_UVS_B) var rgb = pbr_input.material.base_color.rgb;
    @if(VERTEX_UVS_B) let lum = dot(rgb, vec3<f32>(0.299, 0.587, 0.114));
    @if(VERTEX_UVS_B) rgb = mix(vec3<f32>(lum), rgb, 0.68);
    @if(VERTEX_UVS_B) rgb = rgb * vec3<f32>(1.0 + 0.10 * (id - 0.5), 1.0, 1.0 - 0.16 * (id - 0.5)) * (0.86 + 0.24 * id2);
    // Ground tie: the terrain's own macro banks and drift at this spot (full strength from 70 yd, a share of it close up),
    // and the ground's own dryness (the lower the bank, the more the tuft yellows and dulls like the soil under it).
    @if(VERTEX_UVS_B) let wp = in.world_position.xyz;
    @if(VERTEX_UVS_B) let cam_d = length(wp - view.world_position.xyz);
    @if(VERTEX_UVS_B) let far_k = mix(0.45, 1.0, smoothstep(70.0, 240.0, cam_d));
    @if(VERTEX_UVS_B) let m1 = tp_noise(wp.xz / 150.0 + vec2<f32>(17.3, 5.1));
    @if(VERTEX_UVS_B) let m2 = tp_noise(wp.xz / 45.0 + vec2<f32>(3.7, 41.9));
    @if(VERTEX_UVS_B) let bank = (m1 * 0.65 + m2 * 0.35) - 0.5;
    @if(VERTEX_UVS_B) let drift = tp_noise(wp.xz / 210.0 + vec2<f32>(91.0, 13.0)) - 0.5;
    @if(VERTEX_UVS_B) rgb = rgb * vec3<f32>(1.0 + 0.10 * drift, 1.0, 1.0 - 0.12 * drift) * (1.0 + 0.30 * bank * far_k);
    @if(VERTEX_UVS_B) let dry = clamp(-bank * 2.0, 0.0, 1.0) * far_k;
    @if(VERTEX_UVS_B) rgb = mix(rgb, vec3<f32>(dot(rgb, vec3<f32>(0.299, 0.587, 0.114))) * vec3<f32>(1.10, 1.0, 0.72), 0.25 * dry);
    // Field grass keeps its vertex colour as authored (the terrain colour under the blade, lighter at the tip): only the
    // ground tie above is shared with the tufts; no desaturation, no clump tint, and a short soft root shade.
    @if(VERTEX_UVS_B && VERTEX_COLORS) if in.color.a < 0.5 {
        let g_ao = mix(0.78, 1.0, smoothstep(0.0, 0.22, in.uv_b.y));
        let tie = vec3<f32>(1.0 + 0.10 * drift, 1.0, 1.0 - 0.12 * drift) * (1.0 + 0.30 * bank * far_k);
        // The linear HDR frame (`params.x` 2): the vertex colours are the ground's gamma values; decode them.
        var vc = in.color.rgb;
        if cover.params.x > 1.5 {
            vc = select(pow((vc + vec3<f32>(0.055)) / 1.055, vec3<f32>(2.4)), vc / 12.92, vc <= vec3<f32>(0.04045));
        }
        rgb = vc * tie * g_ao / ao;
    }
    @if(VERTEX_UVS_B) pbr_input.material.base_color = vec4<f32>(rgb * ao, pbr_input.material.base_color.a);
    // Field grass stands in the ground's own shadow-map depth: under a low sun every blade read as shadowed by the
    // terrain it grows from (dark green on gold ground at dusk). Its shadow lookup starts a little above the ground and
    // toward the sun, which clears the terrain and still takes tree and building shadows.
    @if(VERTEX_UVS_B && VERTEX_COLORS) if in.color.a < 0.5 && lights.n_directional_lights > 0u {
        let to_sun = lights.directional_lights[0].direction_to_light;
        pbr_input.world_position = vec4<f32>(in.world_position.xyz + vec3<f32>(0.0, 0.35, 0.0) + to_sun * 0.9, in.world_position.w);
    }
    var out: FragmentOutput;
    out.color = apply_pbr_lighting(pbr_input);
    out.color = main_pass_post_lighting_processing(pbr_input, out.color);
    return out;
}
