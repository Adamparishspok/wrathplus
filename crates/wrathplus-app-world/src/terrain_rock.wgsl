// Rock props in the terrain's own look (custom_gltf/terrain_rock.rs): the cliff rock tile triplanar in world space, the moss tile
// over the up-facing parts, both normal maps blended with the whiteout method, then the stock lighting, shadows and fog.
#import bevy_pbr::{
    forward_io::{VertexOutput, FragmentOutput},
    pbr_fragment::pbr_input_from_standard_material,
    pbr_functions::{apply_pbr_lighting, main_pass_post_lighting_processing},
}
#import bevy_pbr::mesh_view_bindings::{lights, view}

@group(#{MATERIAL_BIND_GROUP}) @binding(100) var rock_albedo_t: texture_2d<f32>;
@group(#{MATERIAL_BIND_GROUP}) @binding(101) var rock_albedo_s: sampler;
@group(#{MATERIAL_BIND_GROUP}) @binding(102) var rock_normal_t: texture_2d<f32>;
@group(#{MATERIAL_BIND_GROUP}) @binding(103) var rock_normal_s: sampler;
@group(#{MATERIAL_BIND_GROUP}) @binding(104) var moss_albedo_t: texture_2d<f32>;
@group(#{MATERIAL_BIND_GROUP}) @binding(105) var moss_albedo_s: sampler;
@group(#{MATERIAL_BIND_GROUP}) @binding(106) var moss_normal_t: texture_2d<f32>;
@group(#{MATERIAL_BIND_GROUP}) @binding(107) var moss_normal_s: sampler;
// x = tile size (world units per repeat), y = moss start, z = moss full (up-normal), w = moss strength
@group(#{MATERIAL_BIND_GROUP}) @binding(108) var<uniform> params: vec4<f32>;

fn unpack_normal(t: vec4<f32>) -> vec3<f32> {
    return vec3<f32>(t.xy * 2.0 - 1.0, t.z * 2.0 - 1.0);
}

@fragment
fn fragment(in: VertexOutput, @builtin(front_facing) is_front: bool) -> FragmentOutput {
    var pbr_input = pbr_input_from_standard_material(in, is_front);

    let wp = in.world_position.xyz;
    let n = normalize(pbr_input.world_normal);
    var w = pow(abs(n), vec3<f32>(4.0));
    w = w / max(w.x + w.y + w.z, 0.0001);

    // planes: x faces project onto world (z, y), y faces onto (x, z), z faces onto (x, y)
    let uv_x = wp.zy / params.x;
    let uv_y = wp.xz / params.x;
    let uv_z = wp.xy / params.x;

    let rock = textureSample(rock_albedo_t, rock_albedo_s, uv_x).rgb * w.x
        + textureSample(rock_albedo_t, rock_albedo_s, uv_y).rgb * w.y
        + textureSample(rock_albedo_t, rock_albedo_s, uv_z).rgb * w.z;
    let moss = textureSample(moss_albedo_t, moss_albedo_s, uv_y).rgb;

    // Moss on the up-facing parts; dark rock (crevices) takes it a little sooner, so the edge is not a clean line.
    let lum = dot(rock, vec3<f32>(0.299, 0.587, 0.114));
    let amount = clamp(smoothstep(params.y, params.z, n.y + (0.5 - lum) * 0.25) * select(params.w, 1.0, params.w >= 10.0), 0.0, 1.0);
    let colour = mix(rock, moss, amount);

    // Tangent-space normals per plane, the top plane blended rock to moss, then whiteout into the world.
    var tx = unpack_normal(textureSample(rock_normal_t, rock_normal_s, uv_x));
    var ty = unpack_normal(textureSample(rock_normal_t, rock_normal_s, uv_y));
    var tz = unpack_normal(textureSample(rock_normal_t, rock_normal_s, uv_z));
    let tm = unpack_normal(textureSample(moss_normal_t, moss_normal_s, uv_y));
    ty = normalize(mix(ty, tm, amount));
    tx = vec3<f32>(tx.xy + n.zy, abs(tx.z) * n.x);
    ty = vec3<f32>(ty.xy + n.xz, abs(ty.z) * n.y);
    tz = vec3<f32>(tz.xy + n.xy, abs(tz.z) * n.z);
    let world_n = normalize(tx.zyx * w.x + ty.xzy * w.y + tz.xyz * w.z);

    pbr_input.material.base_color = vec4<f32>(colour, 1.0);
    pbr_input.world_normal = world_n;
    pbr_input.N = world_n;
    // Debug views by the live `[terrain_rock] moss` value: 10 albedo, 11 blended normal, 12 geometric normal as colour,
    // 13 lit with the geometric normal (no normal maps).
    let dbg = params.w;
    if dbg >= 15.5 && dbg < 16.5 {
        pbr_input.flags = pbr_input.flags & ~(1u << 29u);
    }
    if dbg >= 12.5 && dbg < 13.5 {
        pbr_input.world_normal = n;
        pbr_input.N = n;
    }

    var out: FragmentOutput;
    out.color = apply_pbr_lighting(pbr_input);
    out.color = main_pass_post_lighting_processing(pbr_input, out.color);
    if dbg >= 9.5 && dbg < 10.5 {
        out.color = vec4<f32>(colour, 1.0);
    } else if dbg >= 10.5 && dbg < 11.5 {
        out.color = vec4<f32>(world_n * 0.5 + 0.5, 1.0);
    } else if dbg >= 11.5 && dbg < 12.5 {
        out.color = vec4<f32>(n * 0.5 + 0.5, 1.0);
    } else if dbg >= 13.5 && dbg < 14.5 {
        // 14: N.L against the first directional light, and how many there are (red = none)
        if lights.n_directional_lights == 0u {
            out.color = vec4<f32>(1.0, 0.0, 0.0, 1.0);
        } else {
            let nl = max(dot(n, lights.directional_lights[0].direction_to_light), 0.0);
            out.color = vec4<f32>(nl, f32(lights.n_directional_lights) * 0.25, max(n.y, 0.0), 1.0);
        }
    } else if dbg >= 14.5 && dbg < 15.5 {
        // 15: the first directional light's colour (its illuminance scaled down), to see what the PBR path is given
        out.color = vec4<f32>(lights.directional_lights[0].direction_to_light * 0.5 + 0.5, 1.0);
    }
    if dbg >= 16.5 && dbg < 17.5 {
        var sum = vec3<f32>(0.0);
        for (var i: u32 = 0u; i < lights.n_directional_lights; i = i + 1u) {
            sum += lights.directional_lights[i].color.rgb * max(dot(n, lights.directional_lights[i].direction_to_light), 0.0);
        }
        out.color = vec4<f32>(colour * sum * view.exposure * 0.318, 1.0);
    }
    return out;
}
