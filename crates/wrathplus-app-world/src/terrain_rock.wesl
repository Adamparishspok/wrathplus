// Rock props in the terrain's own look (custom_gltf/terrain_rock.rs): the cliff rock tile triplanar in world space, the moss tile
// over the up-facing parts, both normal maps blended with the whiteout method, then the stock lighting, shadows and fog.

import bevy_pbr::render::forward_io::VertexOutput;
import bevy_pbr::render::forward_io::FragmentOutput;
import bevy_pbr::render::pbr_fragment::pbr_input_from_standard_material;
import bevy_pbr::render::pbr_functions::main_pass_post_lighting_processing;
import bevy_pbr::render::mesh_view_bindings::lights;
import bevy_pbr::render::mesh_view_bindings::view;
import bevy_pbr::render::shadows;
import bevy_pbr::render::mesh_view_types;

@group(constants::MATERIAL_BIND_GROUP) @binding(100) var rock_albedo_t: texture_2d<f32>;
@group(constants::MATERIAL_BIND_GROUP) @binding(101) var rock_albedo_s: sampler;
@group(constants::MATERIAL_BIND_GROUP) @binding(102) var rock_normal_t: texture_2d<f32>;
@group(constants::MATERIAL_BIND_GROUP) @binding(103) var rock_normal_s: sampler;
@group(constants::MATERIAL_BIND_GROUP) @binding(104) var moss_albedo_t: texture_2d<f32>;
@group(constants::MATERIAL_BIND_GROUP) @binding(105) var moss_albedo_s: sampler;
@group(constants::MATERIAL_BIND_GROUP) @binding(106) var moss_normal_t: texture_2d<f32>;
@group(constants::MATERIAL_BIND_GROUP) @binding(107) var moss_normal_s: sampler;
// x = tile size (world units per repeat), y = moss start, z = moss full (up-normal), w = moss strength
@group(constants::MATERIAL_BIND_GROUP) @binding(108) var<uniform> params: vec4<f32>;
// The world's own light, as the terrain takes it: ambient and sun colour (gamma-space units, sum clamps at 1) and the
// direction the sunlight travels.
@group(constants::MATERIAL_BIND_GROUP) @binding(109) var<uniform> ambient: vec4<f32>;
@group(constants::MATERIAL_BIND_GROUP) @binding(110) var<uniform> diffuse: vec4<f32>;
@group(constants::MATERIAL_BIND_GROUP) @binding(111) var<uniform> sun_travel: vec4<f32>;

fn unpack_normal(t: vec4<f32>) -> vec3<f32> {
    return vec3<f32>(t.xy * 2.0 - 1.0, t.z * 2.0 - 1.0);
}

@fragment
fn fragment(in: VertexOutput, @builtin(front_facing) is_front: bool) -> FragmentOutput {
    var pbr_input = pbr_input_from_standard_material(in, is_front);

    let wp = in.world_position.xyz;
    // The interpolated mesh normal, turned to face the eye: these props' normals arrive pointing inward (tops read
    // as undersides and took no sun), and `pbr_input.world_normal` only flips by the facing test, which did not fix it.
    var n = normalize(in.world_normal);
    if dot(n, view.world_position.xyz - in.world_position.xyz) < 0.0 {
        n = -n;
    }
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

    // The WoW doodad and terrain shading, `tex * min(ambient + diffuse * N.L, 1)`, not Bevy's PBR sum: the rock
    // then takes exactly the light the ground beside it takes. The shadow sun's map still darkens the sun term.
    var shadow = 1.0;
    let view_z = dot(vec4<f32>(view.view_from_world[0].z, view.view_from_world[1].z, view.view_from_world[2].z, view.view_from_world[3].z), in.world_position);
    for (var i: u32 = 0u; i < lights.n_directional_lights; i = i + 1u) {
        if (lights.directional_lights[i].flags & mesh_view_types::DIRECTIONAL_LIGHT_FLAGS_SHADOWS_ENABLED_BIT) != 0u {
            shadow = min(shadow, shadows::fetch_directional_shadow(i, in.world_position, n, view_z, in.position.xy));
        }
    }
    // The terrain's own sum (terrain.wgsl): ambient + sun N.L clamped, a steep face lit at least by the sky fill,
    // and a flat 30% off in shadow.
    let nl = max(dot(world_n, -sun_travel.xyz), 0.0);
    var light = min(ambient.rgb + diffuse.rgb * nl, vec3<f32>(1.0));
    let steep = 1.0 - clamp(n.y, 0.0, 1.0);
    light = max(light, (ambient.rgb * 1.3 + diffuse.rgb * 0.25) * steep);
    // LAB_ROCK_FILL (sun_travel.w = 1): faces the low sun does not reach keep the sky's fill and a warm ground bounce, strongest on
    // the undersides and far sides, none at night (ambient and the sun colour fall away together).
    if sun_travel.w > 0.5 {
        let away = 1.0 - clamp(nl * 2.0, 0.0, 1.0);
        let fill = (ambient.rgb * 1.35 + diffuse.rgb * vec3<f32>(0.20, 0.15, 0.09)) * (0.5 + 0.5 * (1.0 - clamp(n.y, 0.0, 1.0)));
        light = max(light, fill * away);
    }
    light *= 0.3 * shadow + 0.7;

    var out: FragmentOutput;
    // The linear HDR frame (`ambient.w` = 1): the gamma result decoded to linear light before Bevy's fog, as the terrain.
    var lit = colour * light;
    if ambient.w > 0.5 {
        lit = select(pow((lit + vec3<f32>(0.055)) / 1.055, vec3<f32>(2.4)), lit / 12.92, lit <= vec3<f32>(0.04045));
    }
    out.color = main_pass_post_lighting_processing(pbr_input, vec4<f32>(lit, 1.0));
    // Debug by the live `[terrain_rock] moss` value: 10 shows the bare albedo.
    if params.w >= 9.5 {
        out.color = vec4<f32>(colour, 1.0);
    }
    return out;
}
