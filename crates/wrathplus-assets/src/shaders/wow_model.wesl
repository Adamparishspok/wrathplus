// The model pass for M2, WMO and ground-clutter meshes, lit and fogged in gamma space:
//   M2:           color = clamp01(A + D·I·(4/17)(0.375 + 2μ + 1.875μ²)) × tex × tint, μ = N·L
//   clutter, WMO: color = clamp(ambient + diffuse·max(N·L, 0)) × tex × tint
//   fog:          color = mix(fog_color, color, fog_factor); out = color, raw gamma
// The M2 law is the order-2 SH lobe of `Shaders\Vertex\Model2.bls` (cvar `M2UseShaders`, default
// 1); M2's one FFP light site (`70bdf6`) runs only with that cvar off. Clutter and WMO are the FFP
// light (GL_LIGHTING, GL_LIGHT0, GL_COLOR_MATERIAL); clutter's normal is the terrain normal under
// the tuft, which the reference writes onto the clutter vertex.
// Not built: a specular term (the M2 per-material shininess is only inferred) and the WMO
// per-group authored colour.

// The camera-normal lane runs in the normal prepass, whose view group holds only `view`,
// `globals` and the previous view: `lights` (binding 1) and the shadow maps would alias them.

// Round 4: soft shadows whose penumbra grows with the gap between the caster and the receiver (PCSS), using only the stock
// comparison sampler (Bevy's own PCSS needs extra samplers, past Metal's 16 per stage on these materials). Eight depth loads
// find the average blocker, its distance along the light gives the penumbra (a crisp edge at a character's feet, a soft one
// at its head), then twelve rotated compare taps filter that radius. No blocker nearby: lit, one path.
import bevy_pbr::render::pbr_fragment::pbr_input_from_standard_material;
import bevy_pbr::render::pbr_functions::alpha_discard;
import bevy_pbr::render::pbr_bindings;
import bevy_pbr::render::forward_io::VertexOutput;
import bevy_pbr::render::mesh_view_bindings::view;
import bevy_pbr::render::mesh_bindings::mesh;
import bevy_pbr::render::mesh_types::MESH_FLAGS_SHADOW_RECEIVER_BIT;
import bevy_pbr::render::mesh_functions;
import bevy_pbr::render::pbr_types::STANDARD_MATERIAL_FLAGS_ALPHA_MODE_RESERVED_BITS;
import bevy_pbr::render::pbr_types::STANDARD_MATERIAL_FLAGS_ALPHA_MODE_OPAQUE;
@if(WOW_CAMERA_MOTION) import bevy_pbr::prepass::bindings::previous_view_uniforms;
@if(!WOW_CAMERA_NORMAL) import bevy_pbr::render::mesh_view_bindings::lights;
@if(!WOW_CAMERA_NORMAL) import bevy_pbr::render::pbr_functions::apply_pbr_lighting;
@if(!WOW_CAMERA_NORMAL) import bevy_pbr::render::shadows::fetch_directional_shadow;
@if(!WOW_CAMERA_NORMAL) import bevy_pbr::render::mesh_view_types::DIRECTIONAL_LIGHT_FLAGS_SHADOWS_ENABLED_BIT;
@if(!WOW_CAMERA_NORMAL) import bevy_pbr::render::shadows::get_cascade_index;
@if(!WOW_CAMERA_NORMAL) import bevy_pbr::render::shadows::world_to_directional_light_local;
@if(!WOW_CAMERA_NORMAL) import bevy_pbr::render::mesh_view_bindings::directional_shadow_textures;
@if(!WOW_CAMERA_NORMAL) import bevy_pbr::render::mesh_view_bindings::directional_shadow_textures_comparison_sampler;
@if(SCREEN_SPACE_AMBIENT_OCCLUSION) import bevy_pbr::render::mesh_view_bindings::screen_space_ambient_occlusion_texture;
@if(CONTACT_SHADOWS && DEPTH_PREPASS) import bevy_pbr::render::pbr_functions::calculate_contact_shadow;
@if(CONTACT_SHADOWS && DEPTH_PREPASS) import bevy_pbr::render::mesh_view_bindings::contact_shadows_settings;
@if(CONTACT_SHADOWS && DEPTH_PREPASS) import bevy_pbr::render::mesh_view_types::DIRECTIONAL_LIGHT_FLAGS_CONTACT_SHADOWS_ENABLED_BIT;

@if(!WOW_CAMERA_NORMAL) const SOFT_D3D: array<vec2<f32>, 8> = array(
    vec2(0.125, -0.375), vec2(-0.125, 0.375), vec2(0.625, 0.125), vec2(-0.375, -0.625),
    vec2(-0.625, 0.625), vec2(-0.875, -0.125), vec2(0.375, 0.875), vec2(0.875, -0.875),
);
@if(!WOW_CAMERA_NORMAL) const SOFT_LIGHT: f32 = 0.085;   // penumbra yards per yard of blocker distance
@if(!WOW_CAMERA_NORMAL) const SOFT_SEARCH_YD: f32 = 0.34; // blocker search radius, yards

@if(!WOW_CAMERA_NORMAL) fn soft_cascade(light_id: u32, ci: u32, frag_position: vec4<f32>, n: vec3<f32>) -> f32 {
    let light = &lights.directional_lights[light_id];
    let cascade = &(*light).cascades[ci];
    let normal_offset = (*light).shadow_normal_bias * (*cascade).texel_size * n;
    let depth_offset = (*light).shadow_depth_bias * (*light).direction_to_light.xyz;
    let lp = world_to_directional_light_local(light_id, ci, vec4<f32>(frag_position.xyz + normal_offset + depth_offset, frag_position.w));
    if lp.w == 0.0 {
        return 1.0;
    }
    let layer = i32((*light).depth_texture_base_index + ci);
    let dims = vec2<f32>(textureDimensions(directional_shadow_textures));
    let texel = (*cascade).texel_size;
    let search = clamp(SOFT_SEARCH_YD / texel, 4.0, 40.0);
    var blocker = 0.0;
    var count = 0.0;
    var d3d = SOFT_D3D;
    for (var i = 0; i < 8; i++) {
        let uv = lp.xy + d3d[i] * search / dims;
        let sd = textureLoad(directional_shadow_textures, vec2<i32>(clamp(uv, vec2<f32>(0.0), vec2<f32>(0.9999)) * dims), layer, 0);
        if sd >= lp.z {
            blocker += sd;
            count += 1.0;
        }
    }
    if count < 0.5 {
        return 1.0;
    }
    let cm = (*cascade).clip_from_world;
    let per_yd = length(vec3<f32>(cm[0][2], cm[1][2], cm[2][2]));
    let dist = max(blocker / count - lp.z, 0.0) / max(per_yd, 1e-6);
    let radius = clamp(dist * SOFT_LIGHT / texel, 1.0, 22.0);
    let rot = 6.2831853 * fract(52.9829189 * fract(dot(frag_position.xy * 1.7 + frag_position.zz * 0.9, vec2<f32>(0.06711056, 0.00583715))));
    let cs = vec2<f32>(cos(rot), sin(rot));
    var sum = 0.0;
    for (var j = 0; j < 12; j++) {
        let f = (f32(j) + 0.5) / 12.0;
        let a = f * 6.2831853 * 2.399963;
        let o = vec2<f32>(cos(a), sin(a)) * sqrt(f) * radius;
        let r = vec2<f32>(o.x * cs.x - o.y * cs.y, o.x * cs.y + o.y * cs.x);
        sum += textureSampleCompareLevel(directional_shadow_textures, directional_shadow_textures_comparison_sampler, lp.xy + r / dims, layer, lp.z);
    }
    return sum / 12.0;
}

@if(!WOW_CAMERA_NORMAL) fn soft_directional_shadow(light_id: u32, frag_position: vec4<f32>, n: vec3<f32>, view_z: f32) -> f32 {
    let light = &lights.directional_lights[light_id];
    let ci = get_cascade_index(light_id, view_z);
    if ci >= (*light).num_cascades {
        return 1.0;
    }
    var shadow = soft_cascade(light_id, ci, frag_position, n);
    let next = ci + 1u;
    if next < (*light).num_cascades {
        let far_b = (*light).cascades[ci].far_bound;
        let next_near = (1.0 - (*light).cascades_overlap_proportion) * far_b;
        if -view_z >= next_near {
            shadow = mix(shadow, soft_cascade(light_id, next, frag_position, n), (-view_z - next_near) / (far_b - next_near));
        }
    }
    return shadow;
}

// bevy_pbr 0.18.1's `forward_io::FragmentOutput`. No depth output: a fragment depth write costs
// the pipeline early-Z, so the sky lane pins its depth in the vertex stage.
struct WowFragOut {
    @location(0) color: vec4<f32>,
    // The camera prepass's motion target (`WOW_CAMERA_MOTION`: the camera-normal path under
    // `MotionVectorPrepass`, which TAA brings).
    @if(WOW_CAMERA_MOTION) @location(1) motion_vector: vec2<f32>,
}

// Per-material uniforms at binding 100, in `WowModelExt`'s field order (materials.rs).
//   clutter_fade: x = plateau-end view depth (yd, 0.75·far), y = ramp-zero view depth (the ~70 yd
//     detail-doodad horizon `[0x867958]`), z = the batch marker bits, w = clutter
//   model_flags: x = WMO, y = fade blend twin, z = interior (a WMO interior group, or an interior
//     M2 lit by its SH probe), w = unlit fullbright (M2 UNLIT 0x01 or Mod/Mod2x, or WMO UNLIT on
//     an exterior-group batch; the interior drawer ignores it)
struct ModelParams {
    clutter_fade: vec4<f32>,
    model_flags: vec4<f32>,
    // x = the terrain-shade selector (see the doodad sun), y = the WMO batch order, zw = the
    // UV-scroll seed.
    sun_scale: vec4<f32>,
    // xyz = the animated M2Color tint (identity when static); w = the WMO interior batch class:
    // 0 exterior law, 1 INT, 2 TRANS.
    tint: vec4<f32>,
    // WMO glass, 0 on M2: xyz = the MOMT SIDN (0x10) emissive (gamma /255), w = MOMT WINDOW (0x20).
    sidn: vec4<f32>,
    wmo_unified: vec4<f32>,
    // Rows of `wow_light.matanim`, 0 = identity: x = UV scroll, y = tint, z = texture-transform
    // affine, w = the UI tile's cell clip.
    anim_slots: vec4<f32>,
    stage2: vec4<f32>,
    stage2_anim: vec4<f32>,
    stage2_seed: vec4<f32>,
    light_sphere: vec4<f32>,
};
// 12340 MapObjUDiffuse_T1 + MapObjDiffuse: half-range light, additive residual,
// vertex clamp, then pixel Mod2x. Alpha is coverage, never a lighting lerp.
fn wmo_unified_light(ambient: vec3<f32>, diffuse: vec3<f32>, root_ambient: vec3<f32>, residual: vec4<f32>, ndotl: f32, interior: bool, unlit: bool, window: bool, point: vec3<f32>, emission: vec3<f32>) -> vec3<f32> {
    var a = select(ambient, root_ambient, interior);
    var d = select(diffuse, vec3<f32>(0.0), interior);
    if (interior && window) {
        // 0x7ee750: midpoint of committed bytes, then saturating ambient +16.
        let midpoint = floor((round(ambient * 255.0) + round(diffuse * 255.0)) * 0.5);
        a = min(midpoint + vec3<f32>(16.0), vec3<f32>(255.0)) / 255.0;
        d = midpoint / 255.0;
    }
    let light = clamp(a + d * clamp(ndotl, 0.0, 1.0) + point, vec3<f32>(0.0), vec3<f32>(1.0));
    let primary = select(residual.rgb + (127.0 / 255.0) * light + emission, residual.rgb, unlit && !interior);
    return 2.0 * clamp(primary, vec3<f32>(0.0), vec3<f32>(1.0));
}

fn second_stage_uv(uv: vec2<f32>) -> vec2<f32> {
    if (m.stage2.z > 2.0) { return uv; }
    let uv_t = uv + m.stage2_seed.xy + wow_light.matanim[u32(m.stage2_anim.x)].xy;
    let affine = wow_light.matanim[u32(m.stage2_anim.z)];
    let d = (uv_t - vec2<f32>(0.5)) * vec2<f32>(1.0 + affine.z,1.0 + affine.w);
    let c = 1.0 + affine.x;
    return vec2<f32>(0.5 + d.x*c-d.y*affine.y,0.5+d.x*affine.y+d.y*c);
}
@group(constants::MATERIAL_BIND_GROUP) @binding(101) var second_texture: texture_2d<f32>;
@group(constants::MATERIAL_BIND_GROUP) @binding(102) var second_sampler: sampler;
@group(constants::MATERIAL_BIND_GROUP) @binding(100) var<uniform> m: ModelParams;

// The shared light buffer (`lighting::global_light`, rows as packed there), updated once per
// frame; terrain.wgsl mirrors the prefix, so a tree and the ground under it fog alike.
struct WowLight {
    light_ambient: vec4<f32>, // rgb ambient; w = Mod2x scale
    light_diffuse: vec4<f32>, // rgb sun diffuse; w = clamp-light flag (>0.5 ⇒ saturate)
    light_sun: vec4<f32>,     // xyz sun travel dir (to-light = −xyz); w = directional enable
    light_spec: vec4<f32>,    // terrain's specular (w = its shininess); unread here
    fog_color: vec4<f32>,     // rgb row-7 fog (gamma); w = enable (>0.5)
    fog_params: vec4<f32>,    // x = start, y = end, w = farclip wall; z unused
    // Rows 6-12: the reference's `Model2.bls` order-2 SH probe of the scene light at intensity 1:
    // ambient DC in the c10 `.w` lanes, the sun's bands in c10.xyz, c13 and c16.xyz. Every sun band
    // is linear in the committed colour, so all scale by the intensity (never I²).
    sh_c10_r: vec4<f32>,
    sh_c10_g: vec4<f32>,
    sh_c10_b: vec4<f32>,
    sh_c13_r: vec4<f32>,
    sh_c13_g: vec4<f32>,
    sh_c13_b: vec4<f32>,
    // xyz = the c16 quadratic band (x²−y²) per channel; w unused.
    sh_c16: vec4<f32>,
    _water: array<vec4<f32>, 4>, // rows 13-16: the liquid swatches, unread here
    // x = the SIDN night fraction (1 overnight, 0 by day); yzw = the sun's SH DC at intensity 1.
    grade: vec4<f32>,
    // Rows 18-19: the interior fog, the 4 s camera-in-WMO MFOG crossfade (the scene fog outdoors).
    wmo_fog_color: vec4<f32>,    // rgb interior fog (gamma); w = enable (mirrors fog_color.w)
    wmo_fog_params: vec4<f32>,   // x = start yd, y = end yd; zw unused
    // Row 20 `.x` = the point-light count, then per light `[pos.xyz, range]`, `[rgb, 0]`. Here, not
    // in Bevy's clusterables, which the view layout gives the fragment stage only.
    point_count: vec4<f32>,
    points: array<vec4<f32>, 512>,
    // The interior-prop SH probes, 7 rows per slot (`MAX_PROP_PROBES` = 8192 slots). Only this
    // shader declares this tail; the other shaders bind the same buffer by its prefix.
    prop_probes: array<vec4<f32>, 57344>,
    // Per rig slot (sizes mirrored in rig_palette.rs): the base bone index into `palettes`, whose
    // 3 rows per bone are `rig_from_joint × inverse_bindpose` from the rig's own origin.
    rig_table: array<u32, 2048>,
    // Per rig slot: the CM2 body tint (`model+0x184/188/18c`) packed `0xFFRRGGBB` like the
    // reference's node value (`0x60d840`: `param | 0xff000000`); 0 is identity.
    rig_tint: array<u32, 2048>,
    // Per rig slot: the world origin its palette rows are measured from.
    rig_origin: array<vec4<f32>, 2048>,
    // The mat-anim rows (size mirrored in mat_anim_table.rs), row 0 zero: a UV-scroll delta (xy),
    // a tint delta (xyz), a texture-transform affine `[cos − 1, sin, sx − 1, sy − 1]` or a UI cell.
    matanim: array<vec4<f32>, 2048>,
    // Per rig slot, the straddle waterline (size mirrored in straddle.rs): x = its world height
    // (Bevy Y), y = the side the near copy keeps (+1 above, −1 below, 0 not straddling).
    water_clip: array<vec2<f32>, 2048>,
    palettes: array<vec4<f32>>,
};
@group(constants::MATERIAL_BIND_GROUP) @binding(90) var<storage, read> wow_light: WowLight;

// LAB_LIGHT2 (row 21 table slot 511 `.w` = 1, set by `build_light_data`; 0 = the stock flat ambient): sky-vs-ground hemispheric
// ambient. A surface facing up takes the cool sky light, one facing down the warm ground bounce (the sunlit ground's colour),
// a wall about the stock value. Weighted by the sun's strength, so night and overcast keep their stock ambient.
fn l2_hemi(amb: vec3<f32>, n: vec3<f32>) -> vec3<f32> {
    if (wow_light.points[511].w < 0.5) {
        return amb;
    }
    let sd = wow_light.light_diffuse.rgb;
    let dayk = smoothstep(0.25, 0.55, max(sd.r, max(sd.g, sd.b)));
    let up = clamp(n.y * 0.5 + 0.5, 0.0, 1.0);
    let sky = amb * vec3<f32>(0.92, 1.0, 1.16) * 1.18;
    let ground = amb * vec3<f32>(0.92, 0.80, 0.52) * 0.62 + sd * vec3<f32>(0.075, 0.062, 0.030);
    return mix(amb, mix(ground, sky, smoothstep(0.0, 1.0, up)), dayk);
}

// The linear-HDR lane (`ModernLighting::linear_hdr`, row 20.y): the gamma result above decodes to
// linear light at the exit, so the frame holds linear values for the camera's Bevy tonemapper.
// Off (Classic and default Plus), the raw gamma bytes pass through untouched.
fn linear_frame_on() -> bool {
    return wow_light.point_count.y > 0.5;
}
fn frame_rgb(c: vec3<f32>) -> vec3<f32> {
    if (!linear_frame_on()) {
        return c;
    }
    let g = max(c, vec3<f32>(0.0));
    return select(pow((g + vec3<f32>(0.055)) / 1.055, vec3<f32>(2.4)), g / 12.92, g <= vec3<f32>(0.04045));
}
// A Mod2x source: the blend is `2 × src × dst`, so the decoded multiplier is `decode(2g) / 2`.
fn frame_rgb_mod2x(c: vec3<f32>) -> vec3<f32> {
    if (!linear_frame_on()) {
        return c;
    }
    return frame_rgb(c * 2.0) * 0.5;
}

// The M2 cutout alpha-test reference, 224/255; in sync with `materials::VANILLA_ALPHA_KEY_REF`.
const VANILLA_ALPHA_KEY: f32 = 0.8784314;
// The entity rim never adds more than this share of the lit colour (was 1.3: the lit colour more than doubled at the edge).
const RIM_CAP: f32 = 0.35;
// How much of the shadow map's darkening a character takes (1 = all of it).
const CHAR_SHADOW: f32 = 0.5;

// The detail-doodad pass's stage-0 `D3DSAMP_MIPMAPLODBIAS = +0.25` (`0x6813f4`).
const DETAIL_DOODAD_LOD_BIAS: f32 = 0.25;

// Bevy's `VertexOutput` (same fields, locations and defs; no tangents, morphs or visibility
// ranges) plus our interpolants; the fragment rebuilds a `VertexOutput` from it.
struct WowVsOut {
    @builtin(position) position: vec4<f32>,
    @location(0) world_position: vec4<f32>,
    @location(1) world_normal: vec3<f32>,
    @if(VERTEX_UVS_A) @location(2) uv: vec2<f32>,
    @if(VERTEX_UVS_B) @location(3) uv_b: vec2<f32>,
    @if(VERTEX_COLORS) @location(5) color: vec4<f32>,
    @if(VERTEX_OUTPUT_INSTANCE_INDEX) @location(6) @interpolate(flat) instance_index: u32,
    // The point-light sum `Σ att·sat(N·L)·colour`, per vertex like the reference FFP.
    @location(8) point_lit: vec3<f32>,
    @location(11) unified_light: vec3<f32>,
    // A merged blob's per-placement fade alpha, constant over the placement.
    @if(WOW_MERGED_FADE) @location(9) merged_fade: f32,
    @if(WOW_MERGED_SLOT) @location(10) @interpolate(flat) merged_slot: u32,
    // Last frame's world position, for the camera prepass's motion vectors: the mesh's previous
    // transform for a rigid mesh; a rig has no previous palette, so it reports camera motion only.
    @if(WOW_CAMERA_MOTION) @location(12) previous_world_position: vec4<f32>,
}

// Zero-safe normalize. M2s author `(0,0,0)` normals (`Creature\QuirajProphet`) and the reference
// lights them: `Model2.bls` normalizes with `RSQ`/`MUL`, where `0 × INF` is 0, leaving the SH DC
// term. `normalize(0)` is NaN, which clamps to 0 and blacks the batch. Wrapping `normalize`
// rather than `v · inverseSqrt(l2)` keeps every nonzero normal's bits.
fn wow_normalize(v: vec3<f32>) -> vec3<f32> {
    let l2 = dot(v, v);
    return select(vec3<f32>(0.0), normalize(v), l2 > 1e-12);
}

// The point lights at P. 12340 gathers the four nearest to the receiving unit's own position
// `anchor` by squared distance into an ascending list (`0x834f60`), then seats GL slots 1-3 from
// the farthest down and stops at slot 3 (`0x8353d0`): with four candidates the nearest is never
// committed. Candidacy is the light grid's 20-yd cells (`0x834c70`: `floor(p·0.05)`) inside the
// receiver sphere's sweep (`0x81e400`: `[floor((c − r)·0.05 − 0.5), floor((c + r)·0.05 + 0.5)]`
// on both horizontal axes, no vertical bound) when `reach` (the radius) is known, else the packed
// per-light range. A seated light falls off as `1/(0.7·d + 0.03·d²)`, diffuse only, on the
// submitted normal (no GL_LIGHT_MODEL_TWO_SIDE). Mirrored in terrain.wgsl.
fn point_light_sum(P: vec3<f32>, N: vec3<f32>, anchor: vec3<f32>, reach: f32, nearest3: bool) -> vec3<f32> {
    // Bevy x/z are WoW −y/−x; the cell partition is symmetric under the flip.
    let lo = floor((anchor.xz - vec2<f32>(reach)) * 0.05 - 0.5);
    let hi = floor((anchor.xz + vec2<f32>(reach)) * 0.05 + 0.5);
    let count = u32(wow_light.point_count.x);
    var sel = array<u32, 4>(0u, 0u, 0u, 0u);
    var sd = array<f32, 4>(1e30, 1e30, 1e30, 1e30);
    var n = 0u;
    for (var i = 0u; i < count; i = i + 1u) {
        let pos_range = wow_light.points[2u * i];
        let dv = pos_range.xyz - anchor;
        let d2 = dot(dv, dv);
        if (reach >= 0.0) {
            let cell = floor(pos_range.xz * 0.05);
            if (any(cell < lo) || any(cell > hi)) {
                continue;
            }
        } else if (d2 > pos_range.w * pos_range.w) {
            continue;
        }
        if (n == 4u && d2 >= sd[3]) {
            continue;
        }
        var k = min(n, 3u);
        while (k > 0u && sd[k - 1u] >= d2) {
            sd[k] = sd[k - 1u]; sel[k] = sel[k - 1u];
            k = k - 1u;
        }
        sd[k] = d2; sel[k] = i;
        n = min(n + 1u, 4u);
    }
    var sum = vec3<f32>(0.0);
    // Units (players, NPCs) seat the three nearest of the four candidates, not the reference's three farthest: that quirk
    // dropped the nearest light, so a figure standing at a campfire in a lit village took no light from it.
    let first = select(n - min(n, 3u), 0u, nearest3);
    let last = select(n, min(n, 3u), nearest3);
    for (var s = first; s < last; s = s + 1u) {
        let pos_range = wow_light.points[2u * sel[s]];
        let to_light = pos_range.xyz - P;
        let d = length(to_light);
        let atten = 1.0 / (0.7 * d + 0.03 * d * d);
        let nl = max(dot(N, to_light / max(d, 1e-4)), 0.0);
        sum += wow_light.points[2u * sel[s] + 1u].rgb * (atten * nl);
    }
    return sum;
}

// The centre of the MCNK chunk under P, the light anchor for world-merged clutter, since the
// reference gathers lights per terrain chunk (mirrored in terrain.wgsl). WoW x/y are Bevy −z/−x
// and the grid is symmetric, so snapping Bevy x/z lands on the same cells. The height is the
// vertex's own, not the chunk record's: lights sit near the surface.
fn mcnk_cell_anchor(P: vec3<f32>) -> vec3<f32> {
    let cell = 533.33333 / 16.0;
    let half = 32.0 * 533.33333;
    let ix = floor((half + P.x) / cell);
    let iz = floor((half + P.z) / cell);
    return vec3<f32>((ix + 0.5) * cell - half, P.y, (iz + 0.5) * cell - half);
}

// The doodad fade curve (`0x683f80`, in sync with `model_fade::doodad_fade_alpha`): alpha =
// 1 − (d − start)/range, d = horizontal distance − radius, over a size-bucketed band.
@if(WOW_MERGED_FADE) fn merged_fade_alpha(radius: f32, horiz_dist: f32) -> f32 {
    if (radius > 7.0) {
        return 1.0;
    }
    var start = 150.0;
    var range = 50.0;
    if (radius <= 0.5) {
        start = 40.0;
        range = 10.0;
    } else if (radius <= 2.5) {
        start = 100.0;
        range = 25.0;
    }
    let d = horiz_dist - radius;
    return clamp(1.0 - (d - start) / range, 0.0, 1.0);
}

// Bevy's `forward_io::Vertex` at Bevy's locations (0.18; unchanged in 0.20.1, re-diffed 2026-12-13), plus the palette joints at 10/11 (appended
// by `WowModelExt::specialize` for a mesh with `ATTRIBUTE_WOW_JOINT_INDEX`) and the merged-blob
// attributes at 12/13.
struct WowVertex {
    @builtin(instance_index) instance_index: u32,
    @if(VERTEX_POSITIONS) @location(0) position: vec3<f32>,
    @if(VERTEX_NORMALS) @location(1) normal: vec3<f32>,
    @if(VERTEX_UVS_A) @location(2) uv: vec2<f32>,
    @if(VERTEX_UVS_B) @location(3) uv_b: vec2<f32>,
    @if(VERTEX_COLORS) @location(5) color: vec4<f32>,
    @if(WOW_RIG_SKIN) @location(10) joint_indices: vec4<u32>,
    @if(WOW_RIG_SKIN) @location(11) joint_weights: vec4<f32>,
    // The placement fade sphere: xyz = world centre, w = fade radius.
    @if(WOW_MERGED_FADE) @location(12) fade_sphere: vec4<f32>,
    // The interior-prop SH-probe slot, in place of the per-entity MeshTag payload.
    @if(WOW_MERGED_SLOT) @location(13) merged_slot: u32,
}

@if(WOW_RIG_SKIN) fn wow_rig_slot(instance_index: u32) -> u32 {
    return (mesh_functions::get_tag(instance_index) >> 19u) & 0x7ffu;
}

// Blends the four weighted bones' palette rows into `rig_from_local`, which replaces the mesh's
// world matrix like Bevy's `skin_model`; its translation is relative to `rig_origin[slot]`.
@if(WOW_RIG_SKIN) fn wow_skin_model(instance_index: u32, indices: vec4<u32>, weights: vec4<f32>) -> mat4x4<f32> {
    let base = wow_light.rig_table[wow_rig_slot(instance_index)];
    let b0 = 3u * (base + indices.x);
    let b1 = 3u * (base + indices.y);
    let b2 = 3u * (base + indices.z);
    let b3 = 3u * (base + indices.w);
    let r0 = weights.x * wow_light.palettes[b0]
        + weights.y * wow_light.palettes[b1]
        + weights.z * wow_light.palettes[b2]
        + weights.w * wow_light.palettes[b3];
    let r1 = weights.x * wow_light.palettes[b0 + 1u]
        + weights.y * wow_light.palettes[b1 + 1u]
        + weights.z * wow_light.palettes[b2 + 1u]
        + weights.w * wow_light.palettes[b3 + 1u];
    let r2 = weights.x * wow_light.palettes[b0 + 2u]
        + weights.y * wow_light.palettes[b1 + 2u]
        + weights.z * wow_light.palettes[b2 + 2u]
        + weights.w * wow_light.palettes[b3 + 2u];
    // r0/r1/r2 are the affine's rows; a WGSL matrix is column-major.
    return mat4x4<f32>(
        vec4<f32>(r0.x, r1.x, r2.x, 0.0),
        vec4<f32>(r0.y, r1.y, r2.y, 0.0),
        vec4<f32>(r0.z, r1.z, r2.z, 0.0),
        vec4<f32>(r0.w, r1.w, r2.w, 1.0),
    );
}

// bevy_pbr::skinning's inverse-transpose via the adjugate, verbatim.
@if(WOW_RIG_SKIN) fn inverse_transpose_3x3m(in: mat3x3<f32>) -> mat3x3<f32> {
    let x = cross(in[1], in[2]);
    let y = cross(in[2], in[0]);
    let z = cross(in[0], in[1]);
    let det = dot(in[2], z);
    return mat3x3<f32>(x / det, y / det, z / det);
}

@if(WOW_RIG_SKIN) fn wow_skin_normals(frame_from_local: mat4x4<f32>, normal: vec3<f32>) -> vec3<f32> {
    return wow_normalize(
        inverse_transpose_3x3m(mat3x3<f32>(
            frame_from_local[0].xyz,
            frame_from_local[1].xyz,
            frame_from_local[2].xyz
        )) * normal
    );
}

// Bevy 0.18's `mesh.wgsl` vertex stage plus our skinning and point lights. A `MaterialExtension`
// replaces the whole stage, so this must track Bevy's on upgrades.
@vertex
fn vertex(vertex: WowVertex) -> WowVsOut {
    var out: WowVsOut;

    let mesh_world_from_local = mesh_functions::get_world_from_local(vertex.instance_index);
    // Precision: `frame_from_local` holds the orientation and a small translation, `frame_origin`
    // the ~9 k yd world position, so no f32 product mixes the two (an f32 ULP at 9 k is ~1 mm).
    @if(WOW_RIG_SKIN) var frame_from_local = wow_skin_model(
        vertex.instance_index,
        vertex.joint_indices,
        vertex.joint_weights
    );
    @if(WOW_RIG_SKIN) let frame_origin = wow_light.rig_origin[wow_rig_slot(vertex.instance_index)].xyz;
    @if(!WOW_RIG_SKIN) var frame_from_local = mesh_world_from_local;
    @if(!WOW_RIG_SKIN) let frame_origin = mesh_world_from_local[3].xyz;
    @if(!WOW_RIG_SKIN) frame_from_local[3] = vec4<f32>(0.0, 0.0, 0.0, 1.0);

    @if(VERTEX_NORMALS && WOW_RIG_SKIN) out.world_normal = wow_skin_normals(frame_from_local, vertex.normal);
    @if(VERTEX_NORMALS && !WOW_RIG_SKIN) out.world_normal = mesh_functions::mesh_normal_local_to_world(
        vertex.normal,
        vertex.instance_index
    );

    // Precision: camera-relative to clip space; `clip_from_world × p_world` cancels
    // catastrophically with camera and geometry near 9 k yd. `world_position` is absolute again:
    // lighting and fog need no such precision.
    @if(VERTEX_POSITIONS) let p_cam = (frame_from_local * vec4<f32>(vertex.position, 1.0)).xyz
        + (frame_origin - view.world_position);
    @if(VERTEX_POSITIONS) out.world_position = vec4<f32>(p_cam + view.world_position, 1.0);
    @if(VERTEX_POSITIONS) let view_rot = mat3x3<f32>(
        view.view_from_world[0].xyz,
        view.view_from_world[1].xyz,
        view.view_from_world[2].xyz,
    );
    @if(VERTEX_POSITIONS) out.position = view.clip_from_view * vec4<f32>(view_rot * p_cam, 1.0);
    // WMO batch order (`sun_scale.y`, 0 off WMO): the reference layers coplanar batches by MOBA
    // draw order under depth-write + LEQUAL; Bevy reorders draws, so a later batch must win the
    // reverse-Z GreaterEqual test. Scaling clip z by (1 + n·2⁻²³) raises z/w by n ULPs. Uniform
    // data, not a `DepthBiasState`, which would make every batch index its own pipeline.
    @if(VERTEX_POSITIONS) out.position.z *= 1.0 + m.sun_scale.y * 1.1920929e-7;
    // The WMO-skybox lane (`clutter_fade.z` bit 13): clip z = 0 is reverse-Z infinitely far, so
    // the world always draws over the sky shell (`wrathplus_world::sky_order`).
    @if(VERTEX_POSITIONS && WOW_SKY_DEPTH) out.position.z = 0.0;
    // A fully faded placement leaves the clip volume, so its triangles never rasterize.
    @if(VERTEX_POSITIONS && WOW_MERGED_FADE) let fade_d = distance(view.world_position.xz, vertex.fade_sphere.xz);
    @if(VERTEX_POSITIONS && WOW_MERGED_FADE) out.merged_fade = merged_fade_alpha(vertex.fade_sphere.w, fade_d);
    @if(VERTEX_POSITIONS && WOW_MERGED_FADE) if (out.merged_fade <= 0.0) {
        out.position = vec4<f32>(0.0, 0.0, 2.0, 1.0);
    }
    @if(VERTEX_POSITIONS && WOW_MERGED_FADE && WOW_MERGED_SLOT) out.merged_slot = vertex.merged_slot;

    @if(VERTEX_UVS_A) out.uv = vertex.uv;
    // Env-mapped batches (`clutter_fade.z` bit 12; `texture_unit_lookup[texCoordSet] > 2` at
    // `0x70b8bd`) generate their texcoord per vertex as `Model2.bls` does: in view space
    // R = normalize(P − 2(P·N)N), uv = R.xy·0.5 + 0.5 (`0x70b8d0`). The reference view basis
    // (`0x5c3e70`) and Bevy's −Z-forward one differ only in z, so R.xy needs no fixup.
    @if(VERTEX_UVS_A && VERTEX_POSITIONS && VERTEX_NORMALS) if ((u32(m.clutter_fade.z) & 4096u) != 0u) {
        let p_view = view_rot * p_cam;
        let n_view = normalize(view_rot * out.world_normal);
        let refl = normalize(p_view - 2.0 * dot(p_view, n_view) * n_view);
        out.uv = refl.xy * 0.5 + vec2<f32>(0.5, 0.5);
    }
    @if(VERTEX_UVS_B) out.uv_b = vertex.uv_b;
    @if(VERTEX_UVS_B && VERTEX_POSITIONS && VERTEX_NORMALS) if (m.stage2.x > 0.5 && m.stage2.z > 2.0) {
        let p_view = view_rot * p_cam;
        let n_view = normalize(view_rot * out.world_normal);
        // Wrath Diffuse_T1_Env / Env_T2 / Env_Env: GL sphere map in the
        // right-handed, -Z-forward view basis. Leave the Vanilla UV0 path above alone.
        // Eye-to-vertex incident vector: visible points have p_view.z < 0.
        let refl = reflect(normalize(p_view), n_view);
        out.uv_b = vec2<f32>(0.5) + 0.5 * refl.xy / length(refl + vec3<f32>(0.0, 0.0, 1.0));
    }

    @if(VERTEX_COLORS) out.color = vertex.color;

    @if(VERTEX_OUTPUT_INSTANCE_INDEX) out.instance_index = vertex.instance_index;

    // Point lights: none on WMO surfaces, none here on interior M2 props (their group's MOLR lights
    // are in the SH probe). The receiver is the model's world sphere (`0x834900` copies the
    // object's `[centre, radius]` into the light state), else the instance origin; clutter
    // gathers at its MCNK chunk.
    if (m.model_flags.x > 0.5 || m.model_flags.z > 0.5) {
        out.point_lit = vec3<f32>(0.0);
    } else {
        var anchor = mesh_world_from_local[3].xyz;
        var reach = -1.0;
        if (m.clutter_fade.w > 0.5) {
            anchor = mcnk_cell_anchor(out.world_position.xyz);
        } else if (m.light_sphere.w > 0.0) {
            anchor = (mesh_world_from_local * vec4<f32>(m.light_sphere.xyz, 1.0)).xyz;
            let scale = max(
                length(mesh_world_from_local[0].xyz),
                max(length(mesh_world_from_local[1].xyz), length(mesh_world_from_local[2].xyz)),
            );
            reach = m.light_sphere.w * scale;
        }
        out.point_lit = point_light_sum(out.world_position.xyz, out.world_normal, anchor, reach, (mesh_functions::get_tag(vertex.instance_index) & 0x4000u) != 0u);
    }
    out.unified_light = vec3<f32>(0.0);
    if (m.wmo_unified.w > 0.5) {
        var residual = vec4<f32>(0.0, 0.0, 0.0, 1.0);
        @if(VERTEX_COLORS) residual = out.color;
        out.unified_light = wmo_unified_light(wow_light.light_ambient.rgb, wow_light.light_diffuse.rgb,
            m.wmo_unified.rgb, residual, dot(normalize(out.world_normal), -normalize(wow_light.light_sun.xyz)),
            m.model_flags.z > 0.5, m.model_flags.w > 0.5, m.sidn.w > 0.5, out.point_lit, floor(m.sidn.rgb * 255.0 * 0.5) / 255.0);
    }
    @if(WOW_CAMERA_MOTION) out.previous_world_position = out.world_position;
    @if(WOW_CAMERA_MOTION && VERTEX_POSITIONS && !WOW_RIG_SKIN) out.previous_world_position =
        mesh_functions::get_previous_world_from_local(vertex.instance_index) * vec4<f32>(vertex.position, 1.0);
    return out;
}

// Classic valley haze (lab `ClassicHaze`, rows 5.z in (0, 0.5] and 19.zw = base height, falloff): optical depth of an
// exponential height density integrated along the eye ray, so low ground and water hold haze and ridges clear it.
// Off (z == 0) and under Plus (z > 0.5) it returns 1, so no other path changes.
fn classic_haze(world_pos: vec3<f32>) -> f32 {
    let k = wow_light.fog_params.z;
    if (k <= 0.0 || k > 0.5) { return 1.0; }
    let f = max(wow_light.wmo_fog_params.w, 0.0001);
    let base = wow_light.wmo_fog_params.z;
    let eye = view.world_position.xyz;
    let d = length(world_pos - eye);
    let y0 = eye.y - base;
    let y1 = world_pos.y - base;
    let a = exp(clamp(-f * y0, -4.0, 0.7));
    let b = exp(clamp(-f * y1, -4.0, 0.7));
    var mean_density = 0.5 * (a + b);
    if (abs(f * (y1 - y0)) > 0.02) { mean_density = (a - b) / (f * (y1 - y0)); }
    // Aerial perspective: height-independent distance term beyond 120 yd, so far ridges fade toward the fog (sky) colour in layers.
    let far = exp(-max(d - 120.0, 0.0) * k * 0.01);
    return exp(-d * k * 0.04 * mean_density) * far;
}

@fragment
fn fragment(in: WowVsOut, @builtin(front_facing) is_front: bool) -> WowFragOut {
    // The UI model tile's cell clip: the reference gives each `<Model>` pane its widget rect as the
    // viewport; our panes share an atlas, so the tile passes its cell as a mat-anim row
    // (`anim_slots.w`, `[min.x, min.y, max.x, max.y]` in atlas texels) and this is the scissor.
    if (m.anim_slots.w > 0.5) {
        let r = wow_light.matanim[u32(m.anim_slots.w)];
        if (in.position.x < r.x || in.position.y < r.y
            || in.position.x > r.z || in.position.y > r.w) {
            discard;
        }
    }
    // The far-clip wall: discard past `farclip` (`fog_params.w`, 0 = off) by planar eye depth, as
    // terrain.wgsl does.
    if (wow_light.fog_params.w > 0.0) {
        let clip_z = -(view.view_from_world * vec4<f32>(in.world_position.xyz, 1.0)).z;
        if (clip_z > wow_light.fog_params.w) {
            discard;
        }
    }
    // The straddle split: a translucent model crossing its water plane draws on each side of the
    // water pass (the far copy has `clutter_fade.z` bit 11) and each copy keeps its half, the
    // reference's `M2UseClipPlanes` plane at the waterline. In sync with `straddle::keeps`.
    @if(WOW_WATER_CLIP) let water_clip = wow_light.water_clip[(mesh_functions::get_tag(in.instance_index) >> 19u) & 0x7ffu];
    @if(WOW_WATER_CLIP) if (water_clip.y != 0.0) {
        let far_copy = (u32(m.clutter_fade.z) & 2048u) != 0u;
        let keep_side = select(water_clip.y, -water_clip.y, far_copy);
        if (keep_side * (in.world_position.y - water_clip.x) < 0.0) {
            discard;
        }
    }
    // Rebuild Bevy's `VertexOutput` with the M2 texture transform (in sync with
    // `tex_anim::uv_transform`): uv' = R((uv + t − p) ⊙ s) + p, p = (½, ½), t = `sun_scale.zw`
    // plus its mat-anim delta, R and s from the affine row `[cos − 1, sin, sx − 1, sy − 1]`.
    var vo: VertexOutput;
    vo.position = in.position;
    vo.world_position = in.world_position;
    vo.world_normal = in.world_normal;
    // An env-mapped coordinate takes no UV animation: the reference excludes an env stage from
    // `textureTransform`.
    @if(VERTEX_UVS_A) if ((u32(m.clutter_fade.z) & 4096u) != 0u) {
        vo.uv = in.uv;
    } else {
        let uv_t = in.uv + m.sun_scale.zw + wow_light.matanim[u32(m.anim_slots.x)].xy;
        let affine = wow_light.matanim[u32(m.anim_slots.z)];
        let d = (uv_t - vec2<f32>(0.5, 0.5)) * vec2<f32>(1.0 + affine.z, 1.0 + affine.w);
        let c = 1.0 + affine.x;
        vo.uv = vec2<f32>(0.5 + d.x * c - d.y * affine.y, 0.5 + d.x * affine.y + d.y * c);
    }
    @if(VERTEX_UVS_B) vo.uv_b = in.uv_b;
    @if(VERTEX_COLORS) vo.color = select(in.color, vec4<f32>(1.0), m.wmo_unified.w > 0.5);
    @if(VERTEX_OUTPUT_INSTANCE_INDEX) vo.instance_index = in.instance_index;
    var pbr_input = pbr_input_from_standard_material(vo, is_front);
    var base_color = pbr_input.material.base_color;
    var stage_add = vec3<f32>(0.0);
    @if(VERTEX_UVS_B) if (m.stage2.x > 0.5) {
        let t = textureSampleBias(second_texture, second_sampler, second_stage_uv(in.uv_b), view.mip_bias);
        let op = u32(m.stage2.y);
        // Opaque stage zero contributes no texture alpha. Vertex/material opacity still applies.
        if (m.stage2.w > 0.5) {
            @if(VERTEX_UVS_A) base_color.a = pbr_bindings::material.base_color.a;
            @if(VERTEX_UVS_A && VERTEX_COLORS) base_color.a *= in.color.a;
        }
        if (op == 3u || op == 7u) {
            // Combiners_*_Add and *_AddNA (Shaders\Pixel\arbfp1, patch-3.MPQ): `t0·primary + t1`,
            // the second texel added as it is, outside the primary colour. Add also adds t1's
            // alpha (`primary.a + t1.a`, Mod: `t0.a·primary.a + t1.a`); AddNA leaves it.
            stage_add = t.rgb;
            if (op == 3u) {
                base_color.a += t.a;
            }
        } else if (op == 8u) {
            // Combiners_Add_Mod: `t1·(primary + t0)`, alpha `t1.a·(primary.a + t0.a)`. The lit
            // term keeps the folded tint and vertex colour under t1; t0·t1 adds outside it.
            @if(VERTEX_UVS_A) let t0 = textureSampleBias(
                pbr_bindings::base_color_texture,
                pbr_bindings::base_color_sampler,
                vo.uv,
                view.mip_bias,
            );
            @if(VERTEX_UVS_A) var p = pbr_bindings::material.base_color;
            @if(VERTEX_UVS_A && VERTEX_COLORS) p *= in.color;
            @if(VERTEX_UVS_A) stage_add = t0.rgb * t.rgb;
            @if(VERTEX_UVS_A) base_color = vec4<f32>(p.rgb * t.rgb, t.a * (p.a + t0.a));
        } else {
            let scale = select(1.0, 2.0, op == 4u || op == 6u);
            base_color = vec4<f32>(base_color.rgb * t.rgb * scale, base_color.a);
            if (op != 0u && op != 6u) { base_color.a *= t.a * scale; }
        }
    }
    // WMO MOCV alpha is lighting data (the TRANS lerp, the INT glow mask), and the reference's WMO
    // output alpha is tex.a alone. Bevy folds the vertex alpha into base_color, so re-sample the
    // texel alpha: dividing the fold back out loses everything where MOCV.a ≈ 0.
    @if(VERTEX_COLORS) if (m.model_flags.x > 0.5) {
        @if(VERTEX_UVS_A) base_color.a = textureSampleBias(
            pbr_bindings::base_color_texture,
            pbr_bindings::base_color_sampler,
            vo.uv,
            // The colour's LOD: `pbr_input_from_standard_material` applies `view.mip_bias`, and
            // coverage from another mip erodes out of step with the art.
            view.mip_bias,
        ).a;
        @if(!VERTEX_UVS_A) base_color.a = 1.0;
    }
    // The detail-doodad LOD bias (`0x6813f4`): on the atlases whose alpha pyramid is binary below
    // mip 0 it keeps every fragment below full alpha, so the fade erodes per pixel, not per leaf.
    // wgpu has no sampler LOD bias and the sampler is shared with unbiased batches, so it goes on
    // this sample. Clutter's tint is white and its vertex colour the MCSH grey, so `* vo.color`
    // reproduces Bevy's fold.
    if (m.clutter_fade.w > 0.5) {
        @if(VERTEX_UVS_A) var biased = textureSampleBias(
            pbr_bindings::base_color_texture,
            pbr_bindings::base_color_sampler,
            vo.uv,
            view.mip_bias + DETAIL_DOODAD_LOD_BIAS,
        );
        @if(VERTEX_UVS_A && VERTEX_COLORS) biased = biased * vo.color;
        @if(VERTEX_UVS_A) base_color = biased;
    }
    // The clutter distance fade, the reference's stage-1 ramp: u = (z_eye − 52.5)/17.5 by a
    // camera-space texgen (`0x6b2b80`), so the boundary is a view plane, not a sphere; the ramp is
    // a bilinear read of the 64-texel table `4·(63 − col)` (`0x6b2320`). It multiplies the alpha
    // the cutout tests (ALPHAREF `detailDoodadAlpha` = 128).
    if (m.clutter_fade.w > 0.5) {
        let z_eye = -(view.view_from_world * vec4<f32>(in.world_position.xyz, 1.0)).z;
        // Painted maps: ground plants dither out within about a yard of the eye, so a petal or blade against the
        // camera never fills the screen (2026-12-07, a user frame was half flat purple petals).
        if (wow_light.point_count.z > 0.5) {
            let near_d = distance(view.world_position, in.world_position.xyz);
            let near_n = fract(52.9829189 * fract(dot(floor(in.position.xy), vec2<f32>(0.06711056, 0.00583715))));
            if (smoothstep(0.45, 1.3, near_d) < near_n * 0.98 + 0.01) {
                discard;
            }
        }
        let u = (z_eye - m.clutter_fade.x) / max(m.clutter_fade.y - m.clutter_fade.x, 0.001);
        let ramp = clamp((254.0 - 256.0 * u) / 255.0, 0.0, 252.0 / 255.0);
        if (wow_light.point_count.z > 0.5) {
            // Painted maps (2026-12-06): the ramp thinned tufts into see-through ghosts over bare earth at dusk. Here the
            // tuft keeps its own alpha and whole pixels drop out by a screen-door pattern as the ramp falls, so what is
            // left stays solid.
            let n = fract(52.9829189 * fract(dot(floor(in.position.xy), vec2<f32>(0.06711056, 0.00583715))));
            if (ramp < n * 0.98 + 0.01) {
                discard;
            }
        } else {
            base_color.a = base_color.a * ramp;
        }
    }

    // The MeshTag (mesh_tag.rs): bit 31 = highlight, bit 30 = interior fog; payload bits 0-5 = the
    // fade alpha (a zero payload is untagged, opaque), 19-29 = the rig slot, 6-13 = the ground
    // shade (0 lit, 255 MCSH-shadowed) or, on an interior-prop material, 6-18 = the SH-probe slot.
    let interior_prop = m.model_flags.z > 0.5 && m.model_flags.x < 0.5;
    let raw_tag = mesh_functions::get_tag(in.instance_index);
    let highlighted = (raw_tag & 0x80000000u) != 0u;
    let interior_fogged = (raw_tag & 0x40000000u) != 0u;
    let fade_tag = raw_tag & 0x3fffffffu;
    let alpha6 = f32(fade_tag & 0x3fu) / 63.0;
    var obj_fade = select(alpha6, 1.0, fade_tag == 0u);
    // A merged blob's per-vertex fade composes where the tag fade does, so it feathers the same.
    @if(WOW_MERGED_FADE) obj_fade = obj_fade * in.merged_fade;
    // The body tint (an aura colouring the whole model), by rig slot, 0 = identity: the material
    // ambient+diffuse colour (gx SetState(1), GL_COLOR_MATERIAL), so it multiplies the light sum
    // inside the clamp, never the emission.
    let tint_word = wow_light.rig_tint[(fade_tag >> 19u) & 0x7ffu];
    let inst_tint = select(
        vec3<f32>(
            f32((tint_word >> 16u) & 0xffu),
            f32((tint_word >> 8u) & 0xffu),
            f32(tint_word & 0xffu),
        ) * (1.0 / 255.0),
        vec3<f32>(1.0),
        tint_word == 0u,
    );
    // The blend twin re-applies its source's cutout: the reference scales ALPHAREF with the fade,
    // so the cutoff stays tex.a < 224/255 on the unfaded alpha. Only for a source batch that
    // alpha-tests (bit 10): ALPHAREF keys on the stored blend mode.
    if ((u32(m.clutter_fade.z) & 1024u) != 0u && base_color.a < VANILLA_ALPHA_KEY) {
        discard;
    }
    // The depth-prime twin (`M2UseZFill`) masks colour writes, so only the discards above shape its
    // depth. No early return: naga's MSL backend miscompiles the dead tail ("redefinition of
    // '_tmp'").
    // A Mod2x stage can reach alpha 2; saturated as 3.3.5a's 8-bit framebuffer saturates it.
    @if(VERTEX_COLORS) if (m.wmo_unified.w > 0.5) { base_color.a *= in.color.a; }
    let faded_alpha = clamp(base_color.a * obj_fade, 0.0, 1.0);
    let base = alpha_discard(pbr_input.material.flags, pbr_input.material.alpha_cutoff, base_color);

    // --- Lighting --------------------------------------------------------------------------------
    let is_clutter = m.clutter_fade.w > 0.5;
    let L = -normalize(wow_light.light_sun.xyz);
    // `wow_normalize`: an authored zero normal reaches here on the unskinned lane.
    let n_m2 = wow_normalize(pbr_input.world_normal);
    // Bevy negates `world_normal` on back faces of double-sided materials (foliage, every WMO
    // face); the reference never enables GL_LIGHT_MODEL_TWO_SIDE (`0x59ce30`), so undo it.
    // Characters (units, tag bit 14) are the exception: their two-sided shells (collar, cuff, hem, hair cards) are lit
    // by the normal that faces the eye on either side, as a card has no "outer" side. With the reference's rule the back
    // face of a hair lock was lit by a normal turned away from the sun and the eye: near black, with a full fresnel rim.
    let char_two_sided = (raw_tag & 0x4000u) != 0u && m.model_flags.x < 0.5 && m.clutter_fade.w < 0.5;
    let n_lit = select(select(-n_m2, n_m2, is_front), n_m2, char_two_sided);
    let ndotl = max(dot(n_lit, L), 0.0);
    var sun_visibility = 1.0;
    // World buffer only. Booth buffers keep this spare lane zero; interior probes remain intact.
    if (wow_light.sh_c16.w > 0.5 && m.model_flags.z < 0.5 &&
        (mesh[in.instance_index].flags & MESH_FLAGS_SHADOW_RECEIVER_BIT) != 0u) {
        @if(!WOW_CAMERA_NORMAL) let view_z = (view.view_from_world * in.world_position).z;
        @if(!WOW_CAMERA_NORMAL) for (var i = 0u; i < lights.n_directional_lights; i += 1u) {
            if ((lights.directional_lights[i].flags & DIRECTIONAL_LIGHT_FLAGS_SHADOWS_ENABLED_BIT) != 0u) {
                sun_visibility *= soft_directional_shadow(i, in.world_position, n_lit, view_z);
                // Bevy's built-in contact shadow (`WOW_CONTACT_SHADOWS=1` puts `ContactShadows` on the world camera and
                // flags the sun): a short depth-buffer march toward the sun that grounds what the cascades miss.
                @if(!WOW_CAMERA_NORMAL && CONTACT_SHADOWS && DEPTH_PREPASS)
                // Not ground clutter: its crossed cards sit in the depth buffer a few inches apart, so every tuft
                // shadowed itself solid black under a low sun.
                if (sun_visibility > 0.0 && contact_shadows_settings.linear_steps > 0u && m.clutter_fade.w < 0.5
                        && (lights.directional_lights[i].flags & DIRECTIONAL_LIGHT_FLAGS_CONTACT_SHADOWS_ENABLED_BIT) != 0u) {
                    sun_visibility *= calculate_contact_shadow(in.world_position.xyz, in.position.xy,
                        lights.directional_lights[i].direction_to_light, contact_shadows_settings.linear_steps);
                }
            }
        }
        // Round 4: rain light is soft and shadowless (the wet lever is row 20.z = 1 + wet).
        sun_visibility = mix(sun_visibility, 1.0, clamp(wow_light.point_count.z - 1.0, 0.0, 1.0) * 0.9);
        // A character's own hair, collar and hood throw hard-edged, shadow-map-sized blocks across its face and neck
        // (a dark jagged patch at the temple and cheek). Units take the cast shadows at CHAR_SHADOW strength, so
        // a tree or wall still shades them but a lock of hair no longer blacks out a cheek.
        if (char_two_sided) {
            sun_visibility = mix(1.0, sun_visibility, CHAR_SHADOW);
        }
    }
    var ao = 1.0;
    // Indoor lighting is authored/MOCV or a probe mixing ambient and direct lobes.
    // Do not darken it until those terms can be separated without ABI changes.
    @if(SCREEN_SPACE_AMBIENT_OCCLUSION) if (m.model_flags.z < 0.5 && m.model_flags.x < 0.5) {
        ao = textureLoad(screen_space_ambient_occlusion_texture, vec2<i32>(in.position.xy), 0).r;
    }
    let amb_h = l2_hemi(wow_light.light_ambient.rgb, n_lit);
    var ambient_nl = amb_h;
    @if(SCREEN_SPACE_AMBIENT_OCCLUSION) ambient_nl *= ao;
    var lit_nl = clamp(ambient_nl + wow_light.light_diffuse.rgb * ndotl, vec3<f32>(0.0), vec3<f32>(1.0));
    if (wow_light.sh_c16.w > 0.5 && m.model_flags.z < 0.5) {
        lit_nl = clamp(ambient_nl + wow_light.light_diffuse.rgb * ndotl * sun_visibility, vec3<f32>(0.0), vec3<f32>(1.0));
    }
    // The order-2 SH basis, shared by the exterior lobe and the interior probes.
    let quad = vec4<f32>(n_lit.x * n_lit.y, n_lit.y * n_lit.z, n_lit.z * n_lit.z, n_lit.x * n_lit.z);
    let n1 = vec4<f32>(n_lit, 1.0);
    let x2y2 = n_lit.x * n_lit.x - n_lit.y * n_lit.y;
    // Exterior doodads and entities: the header's `Model2.bls` lobe at the per-instance intensity
    // I, `[node+0xa4]` (animator targets 2.5 lit and 0.5 shadowed, `0x69e4ad`/`0x69e280`; 1.0
    // indoors, `0x69e36b`). `sun_scale.x` picks the family:
    //   ≥ 0.85: an entity M2, 2.5 mixed toward 0.5 by the tag's shade byte (ramped like `0x69e770`)
    //   0.5..0.85: a doodad (ADT MDDF or WMO MODD, both `CMapDoodadDef`): 1.0, never 2.5
    //   < 0.5: a doodad on MCSH-shadowed ground: 0.5
    // Deviation: `min(I, 1)`. The reference bakes I into the SH unclamped (`0x71c4e0`), so a lit
    // entity commits ×2.5 there and ×1.0 here; lifting the cap takes sun-facing surfaces past 1.0.
    // `entity_shade::LIT_T` aims the lit ramp at 1.0 because of it: lift the cap and set `LIT_T`
    // back to 0.0 together.
    let inst_shade = select(f32((fade_tag >> 6u) & 0xffu) / 255.0, 0.0, interior_prop);
    let mat_shade = select(0.0, 1.0, m.sun_scale.x < 0.5);
    let shade_t = max(mat_shade, inst_shade);
    let mid_band = m.sun_scale.x >= 0.5 && m.sun_scale.x < 0.85;
    let intensity = min(select(mix(2.5, 0.5, shade_t), 1.0, mid_band), 1.0);
    // One `intensity` multiply covers every sun band (never I²); the c10 `.w` ambient does not
    // scale. `pack_model_core_rows` packs the same closed form.
    let sun_dc = wow_light.grade.yzw * intensity;
    var sun_lobe = vec3<f32>(
        wow_light.sh_c10_r.w + sun_dc.x
            + intensity
                * (dot(wow_light.sh_c10_r.xyz, n_lit) + dot(wow_light.sh_c13_r, quad)
                    + wow_light.sh_c16.x * x2y2),
        wow_light.sh_c10_g.w + sun_dc.y
            + intensity
                * (dot(wow_light.sh_c10_g.xyz, n_lit) + dot(wow_light.sh_c13_g, quad)
                    + wow_light.sh_c16.y * x2y2),
        wow_light.sh_c10_b.w + sun_dc.z
            + intensity
                * (dot(wow_light.sh_c10_b.xyz, n_lit) + dot(wow_light.sh_c13_b, quad)
                    + wow_light.sh_c16.z * x2y2),
    );
    if (wow_light.sh_c16.w > 0.5 && m.model_flags.z < 0.5) {
        let ambient = vec3<f32>(wow_light.sh_c10_r.w, wow_light.sh_c10_g.w, wow_light.sh_c10_b.w);
        sun_lobe = ambient + (sun_lobe - ambient) * sun_visibility;
    }
    sun_lobe += amb_h - wow_light.light_ambient.rgb;
    @if(SCREEN_SPACE_AMBIENT_OCCLUSION) sun_lobe -= vec3<f32>(wow_light.sh_c10_r.w, wow_light.sh_c10_g.w, wow_light.sh_c10_b.w) * (1.0 - ao);
    // Clamp the sum, never a term: the lobe's own ringing dips to −0.037·C near μ ≈ −0.53, and a
    // per-term clamp would erase it.
    let lit_doodad = clamp(sun_lobe, vec3<f32>(0.0), vec3<f32>(1.0));
    // WMO and clutter take the FFP N·L light with no terrain shade; the lobe needs the directional
    // light on (`light_sun.w`).
    let is_wmo = m.model_flags.x > 0.5;
    let is_interior = m.model_flags.z > 0.5;
    let use_doodad_shade = (wow_light.light_sun.w > 0.5) && !is_clutter && !is_wmo;
    // Characters outside (units only: players, creatures, NPCs, by the tag's CHARACTER_BIT 14 that
    // the shade walk sets; never GameObjects, clutter or doodads; `points[511]` = [rim, form,
    // spec]): the SH lobe wraps the sun so far round that a body reads flat, so `form` blends
    // toward a harder N·L with the key ×1.15 and the ambient ×0.85 at form 1 (×0.45 overnight, so
    // night gains contrast, not brightness).
    let m2_knobs = wow_light.points[511];
    let is_entity = m.sun_scale.x >= 0.85 && m.sun_scale.x < 1.5 && !is_wmo && !is_interior
        && !is_clutter && (fade_tag & 0x4000u) != 0u;
    var lit_ent = lit_doodad;
    if (is_entity && use_doodad_shade && m2_knobs.y > 0.0) {
        let f = m2_knobs.y;
        let hard = clamp(
            ambient_nl * (1.0 - f * (0.15 + 0.4 * wow_light.grade.x))
                + wow_light.light_diffuse.rgb * (ndotl * sun_visibility * intensity * (1.0 + 0.15 * f)),
            vec3<f32>(0.0),
            vec3<f32>(1.0),
        );
        lit_ent = mix(lit_doodad, hard, clamp(f, 0.0, 1.0));
    }
    // A faint moon-blue floor on units, so a figure reads as a silhouette on the darkest night; far below any day value.
    // 2026-12-11 (render lane, PS15 lake_night: "player armour nearly black"): the floor was 0.03/0.04/0.06, below what a dark
    // armour albedo turns into anything readable. By day it is far under the lit value, so only night sees the new floor.
    if (is_entity) {
        lit_ent = max(lit_ent, vec3<f32>(0.075, 0.095, 0.150));
    }
    let lit_exterior = select(lit_nl, lit_ent, use_doodad_shade);
    // WMO interior groups (`groupFlags & 0x48 == 0`) by batch class (`tint.w`): INT (1) is unlit
    // `tex × MOCV`; TRANS (2) is the reference's two passes, lit × MOCV.a + unlit × (1 − MOCV.a),
    // as one lerp; EXT (0) is `lit_nl`. A WINDOW batch (MOMT 0x20) on the interior drawer lights
    // with ambient = diffuse = the Direct/Ambient midpoint, ambient +16/255 (`0x6d37e0`).
    var trans_a = 1.0;
    @if(VERTEX_COLORS) trans_a = in.color.a;
    let window_mid = 0.5 * (wow_light.light_ambient.rgb + wow_light.light_diffuse.rgb);
    let lit_window = clamp(
        window_mid + vec3<f32>(16.0 / 255.0) + window_mid * ndotl,
        vec3<f32>(0.0),
        vec3<f32>(1.0),
    );
    let lit_int_base = select(lit_nl, lit_window, m.sidn.w > 0.5);
    var lit_wmo_interior = vec3<f32>(1.0);
    if (m.tint.w > 1.5) {
        lit_wmo_interior = mix(vec3<f32>(1.0), lit_int_base, trans_a);
    } else if (m.tint.w < 0.5) {
        lit_wmo_interior = lit_int_base;
    }
    // Interior M2 props (WMO MODD doodads): the reference commits the prop's MODD colour through a
    // fixed-axis diffuse lobe plus its group's MOLR lights as an order-2 SH probe, folded at spawn
    // by `lighting::prop_probe_coeffs` and evaluated here per fragment (the reference: per vertex).
    // Its soft wrap (≈ 0.088·C side-on) is the reference's response, not a max(N·L, 0).
    // A merged blob bakes the slot per vertex; its tag carries only fog and alpha.
    @if(WOW_MERGED_SLOT) let probe = 7u * in.merged_slot;
    @if(!WOW_MERGED_SLOT) let probe = 7u * ((fade_tag >> 6u) & 0x1fffu);
    let lit_m2_interior = clamp(
        vec3<f32>(
            dot(wow_light.prop_probes[probe + 0u], n1)
                + dot(wow_light.prop_probes[probe + 3u], quad)
                + wow_light.prop_probes[probe + 6u].x * x2y2,
            dot(wow_light.prop_probes[probe + 1u], n1)
                + dot(wow_light.prop_probes[probe + 4u], quad)
                + wow_light.prop_probes[probe + 6u].y * x2y2,
            dot(wow_light.prop_probes[probe + 2u], n1)
                + dot(wow_light.prop_probes[probe + 5u], quad)
                + wow_light.prop_probes[probe + 6u].z * x2y2,
        ),
        vec3<f32>(0.0),
        vec3<f32>(1.0),
    );
    let lit_interior = select(lit_m2_interior, lit_wmo_interior, is_wmo);
    // The authored-rig lane (`ShadeSel::Rig`, glue scenes): the scene's lights are folded into
    // probe slot 0 of the material's own buffer, which `lit_m2_interior` already evaluated (tag 0).
    let is_rig = m.sun_scale.x >= 1.5;
    let lit = select(select(lit_exterior, lit_interior, is_interior), lit_m2_interior, is_rig);
    // Gamma-space albedo: lighting runs on the authored byte values. `m.tint` plus its mat-anim
    // delta is the animated M2Color tint.
    let anim_tint = m.tint.rgb + wow_light.matanim[u32(m.anim_slots.y)].xyz;
    let albedo = base.rgb * anim_tint;
    // An unlit batch replaces the lit path: fullbright, with only the highlight added (below).
    let is_emissive = m.model_flags.w > 0.5;
    // SIDN night glow: the emissive × the night fraction (ramping 20:30→21:30, 06:00→07:00), a
    // GL_EMISSION term inside the clamped lit sum, on lit lanes only.
    var sidn_w = 1.0;
    if (is_interior && is_wmo) {
        if (m.tint.w > 1.5) {
            sidn_w = trans_a; // TRANS: weighted by its lit pass
        } else if (m.tint.w > 0.5) {
            sidn_w = 0.0; // INT: unlit, so no emission
        }
    }
    let sidn_e = m.sidn.rgb * (wow_light.grade.x * sidn_w);
    // Entity M2s with `form` on: the torch sum rolls off into the headroom the lit term leaves,
    // `(1 − lit)(1 − e^−p)`, so a close torch keeps its N·L side-to-side gradient and the albedo
    // instead of saturating the whole body to flat full-bright.
    var point_diffuse = in.point_lit;
    if (is_entity && m2_knobs.y > 0.0) {
        let rolled = max(vec3<f32>(1.0) - lit, vec3<f32>(0.0)) * (vec3<f32>(1.0) - exp(-in.point_lit));
        point_diffuse = mix(in.point_lit, rolled, clamp(m2_knobs.y, 0.0, 1.0));
    }

    // The hover/target highlight (tag bit 31): the scene's committed ambient
    // (`0x614576`-`0x6145bd`), added to the batch colour inside the final clamp, lit or unlit
    // (`c29`). Sampled live, where the reference holds the value sampled when the highlight
    // began: a unit's tag has no slot to hold a colour, and the ambient moves slowly.
    let highlight = select(vec3<f32>(0.0), wow_light.light_ambient.rgb, highlighted);
    // The FFP combine: the light sum (lit, point lights, emission) clamps first and the texture
    // modulates it, `tex × clamp(C·sum + emission)`, with C the GL_COLOR_MATERIAL colour (MOCV on
    // WMO, the body tint on M2). The WMO branch divides Bevy's MOCV fold back out, guarded; a dim
    // channel's product is ~0 either way.
    var lit_rgb: vec3<f32>;
    @if(VERTEX_COLORS) if (is_wmo) {
        let vc = in.color.rgb;
        let primary = clamp(
            vc * (lit + point_diffuse) + sidn_e + highlight,
            vec3<f32>(0.0),
            vec3<f32>(1.0),
        );
        let tex_rgb = base.rgb / max(vc, vec3<f32>(1.0 / 255.0));
        lit_rgb = tex_rgb * m.tint.rgb * primary;
        if (is_interior && m.tint.w > 0.5 && m.tint.w < 1.5) {
            // INT: the reference's interior pixel shader, `tex·MOCV.rgb·(1 + 4·MOCV.a)` with only
            // the framebuffer's final clamp.
            lit_rgb = clamp(
                tex_rgb * m.tint.rgb * vc * (1.0 + 4.0 * trans_a),
                vec3<f32>(0.0),
                vec3<f32>(1.0),
            );
        }
    } else {
        // An M2: the body tint multiplies the light terms as MOCV does above. A WMO surface has
        // no tint slot, so the WMO branch leaves it out.
        let primary = clamp(
            inst_tint * (lit + point_diffuse) + sidn_e + highlight,
            vec3<f32>(0.0),
            vec3<f32>(1.0),
        );
        lit_rgb = albedo * primary;
    }
    // A WMO batch without MOCV lands here too; its tint slot is the identity slot 0.
    @if(!VERTEX_COLORS) let primary = clamp(
        inst_tint * (lit + point_diffuse) + sidn_e + highlight,
        vec3<f32>(0.0),
        vec3<f32>(1.0),
    );
    @if(!VERTEX_COLORS) lit_rgb = albedo * primary;
    // The unlit path: an M2's unlit program outputs `c28 + c29` (`0x70c663`-`0x70c693` fold the
    // tint·M2Color term into `c29` beside the highlight), so the texel modulates
    // `clamp(C·tint + highlight)`, C the M2Color. A WMO keeps the plain modulate.
    var unlit_rgb = albedo * inst_tint;
    if (!is_wmo) {
        // The constant M2Color rides the vertex colour, which Bevy folded into `base`.
        @if(VERTEX_COLORS) let unlit_c = in.color.rgb * anim_tint;
        @if(VERTEX_COLORS) let unlit_tex = base.rgb / max(in.color.rgb, vec3<f32>(1.0 / 255.0));
        @if(!VERTEX_COLORS) let unlit_c = anim_tint;
        @if(!VERTEX_COLORS) let unlit_tex = base.rgb;
        let unlit_sum = unlit_c * inst_tint + highlight;
        unlit_rgb = unlit_tex * clamp(unlit_sum, vec3<f32>(0.0), vec3<f32>(1.0));
    }
    // Painted dusk (row 20.z lane, 20.w = WOW_RIM switch), exterior M2s only: a low sun warms the
    // lit result and backlights silhouettes seen toward the sun (additive, <=0.75, pow 2).
    if (wow_light.point_count.z > 0.5 && wow_light.point_count.w > 0.5 && !is_wmo && !is_interior) {
        let sun_low = 1.0 - smoothstep(0.342, 0.707, L.y); // full below 20 deg, gone by 45
        let sd = wow_light.light_diffuse.rgb;
        let warm = sd / max(max(sd.r, max(sd.g, sd.b)), 1e-3);
        let facing = clamp(dot(n_lit, L), 0.0, 1.0);
        // Warm where the sun lands, a slightly cooler and darker fill on the sides it misses.
        lit_rgb *= mix(vec3<f32>(1.0), warm, 0.15 * sun_low * facing)
            * mix(vec3<f32>(1.0), vec3<f32>(0.82, 0.88, 1.0), 0.5 * sun_low * (1.0 - facing));
        let vdir = normalize(view.world_position.xyz - in.world_position.xyz); // to-eye
        let lh = normalize(vec3<f32>(L.x, 0.0, L.z) + vec3<f32>(1e-5, 0.0, 0.0));
        let toward = max(dot(-vdir, lh), 0.0);
        lit_rgb += sd * (0.75 * pow(1.0 - max(dot(n_lit, vdir), 0.0), 2.0) * toward * sun_low * sun_visibility);
    }
    // Entity form shaping, exposure-independent: scale the lit result 0.6..1.4 by half-Lambert
    // toward the key (the sun, or the moon side when the sun is below the horizon, lifted 30%
    // toward up) so every grade keeps a lit and a shaded side at about the same mean.
    let key_dir = normalize(select(-L, L, L.y > -0.05) + vec3<f32>(0.0, 0.3, 0.0));
    if (is_entity && !is_emissive && m2_knobs.y > 0.0) {
        let h = clamp(dot(n_lit, key_dir) * 0.5 + 0.5, 0.0, 1.0);
        lit_rgb *= mix(1.0, 0.6 + 0.8 * h, clamp(m2_knobs.y, 0.0, 1.0));
    }
    // Entity hemisphere ambient, day and outdoors: faces turned up take the sky's cool, faces turned down the ground's
    // warm bounce (the same split props and buildings get from `[model_light] hemi`). A tint about 1, so the mean holds.
    if (is_entity && !is_emissive && !is_interior) {
        let sdh = wow_light.light_diffuse.rgb;
        let dayh = smoothstep(0.25, 0.55, max(sdh.r, max(sdh.g, sdh.b)));
        let uph = clamp(n_lit.y * 0.5 + 0.5, 0.0, 1.0);
        lit_rgb *= mix(vec3<f32>(1.0), mix(vec3<f32>(1.07, 0.97, 0.84), vec3<f32>(0.93, 1.0, 1.12), uph), dayh);
    }
    // Entity rim: a thin fresnel edge (pow 4) in the light's own colour, sliding from the sky
    // ambient (floor: overcast, night) to the sun/moon as it moves behind the body from the camera,
    // plus the nearby torches' warmth, added as light so it reads as a backlight on dark plate.
    // `points[511].x` is the strength (0 off).
    // The lift is capped at `RIM_CAP` x the lit colour: cloth and hair take at most a soft broad edge light, never a
    // satin or glassy sheen (the inside of an open shell used to take a full fresnel from its away-facing normal).
    if (is_entity && m2_knobs.x > 0.0) {
        let vdir = normalize(view.world_position.xyz - in.world_position.xyz); // to-eye
        let fres = pow(1.0 - clamp(dot(n_lit, vdir), 0.0, 1.0), 4.0);
        let back = clamp(dot(-vdir, L) * 0.5 + 0.5, 0.0, 1.0);
        // The sky/sun part is capped at 1.3× the local lit colour, so by day it never reads as
        // a white halo; the torch part is not (night and crypt keep the rim3 response).
        let sky_rim = (wow_light.light_ambient.rgb * 0.5
            + wow_light.light_diffuse.rgb * (sun_visibility * (0.45 + 1.2 * back * back)))
            * (m2_knobs.x * fres);
        let torch_rim = 0.6 * min(in.point_lit, vec3<f32>(1.0)) * (m2_knobs.x * fres);
        // Night and overcast: a moon-blue edge that does not scale with the (tiny) lit colour, so the silhouette of a dark
        // plate figure reads against the dark ground by sky/moon fill (render lane 2026-12-11).
        let dim_day = 1.0 - smoothstep(0.12, 0.45, max(wow_light.light_diffuse.r, max(wow_light.light_diffuse.g, wow_light.light_diffuse.b)));
        let night_rim = vec3<f32>(0.10, 0.14, 0.26) * (fres * m2_knobs.x * dim_day);
        lit_rgb += min(sky_rim, RIM_CAP * lit_rgb) + torch_rim + night_rim;
    }
    // White and pale cloth (NPC robes) lit to 1.0 reads as a flat white cutout (render lane round 2; PS16 village lane: "NPC white robes flat and
    // too bright"). A hue-preserving shoulder above 0.72 keeps the folds' shading below white, and a slight cool on the shaded half.
    if (is_entity && !is_emissive && !is_interior) {
        let me = max(lit_rgb.r, max(lit_rgb.g, lit_rgb.b));
        let mo = select(me, 0.72 + (me - 0.72) * 0.45, me > 0.72);
        lit_rgb = lit_rgb * (mo / max(me, 0.0001));
    }
    // Plate glint (`points[511].z`, WOW_M2_SPEC): Blinn on the shared key, opaque character
    // batches only, masked by the INVERTED texel alpha (1 − a), so an unmasked opaque texture
    // (alpha 1) gets none; capped at 0.35 × the albedo so it reads as painted steel, not chrome.
    let opaque = (pbr_input.material.flags & STANDARD_MATERIAL_FLAGS_ALPHA_MODE_RESERVED_BITS)
        == STANDARD_MATERIAL_FLAGS_ALPHA_MODE_OPAQUE;
    if (is_entity && opaque && !is_emissive && m2_knobs.z > 0.0) {
        let vdir = normalize(view.world_position.xyz - in.world_position.xyz);
        let hv = normalize(key_dir + vdir);
        let key_c = wow_light.light_diffuse.rgb * sun_visibility + 0.5 * min(in.point_lit, vec3<f32>(1.0));
        let spec = key_c * (pow(max(dot(n_lit, hv), 0.0), 28.0) * (1.0 - clamp(base_color.a, 0.0, 1.0)) * m2_knobs.z);
        lit_rgb += min(spec, 0.35 * albedo);
    }
    // Cast shadows by day take the sky's cool tint and go deeper (as the ground, terrain.wgsl): a character or prop in a tree's
    // shadow reads as shaded, not just dimmer. Exterior only; the sun's strength gates it.
    if (!is_interior && !is_emissive && wow_light.point_count.z > 0.5) {
        let sdv = wow_light.light_diffuse.rgb;
        let dayk = smoothstep(0.25, 0.55, max(sdv.r, max(sdv.g, sdv.b)));
        lit_rgb *= mix(vec3<f32>(1.0), vec3<f32>(0.72, 0.80, 0.95), (1.0 - sun_visibility) * dayk);
    }
    // Rain wetness on everything outdoors (render lane 2026-12-11; PS16: "ground does not appear wet", wet rooftops, darker timber):
    // the lab packs wetness into row 20.z as 1 + wet. Albedo darkens and turns a little richer, and faces turned up (roofs, tops of
    // crates, plate shoulders) pick up a cool sky sheen at grazing angles.
    let wet_m = clamp(wow_light.point_count.z - 1.0, 0.0, 1.0);
    if (wet_m > 0.0 && !is_emissive && !is_interior && !is_wmo) {
        let wn_up = clamp(n_lit.y, 0.0, 1.0);
        let wv = normalize(view.world_position.xyz - in.world_position.xyz);
        let wf = pow(1.0 - clamp(dot(n_lit, wv), 0.0, 1.0), 3.0);
        lit_rgb *= 1.0 - 0.20 * wet_m;
        lit_rgb += wow_light.fog_color.rgb * (wet_m * (0.05 + 0.22 * wf) * (0.4 + 0.6 * wn_up));
    }
    // Bevy's lighting on old-format models (ECO9, 2026-12-14; `points[510]` = [gain, 0, 0, 0], 0 = the old lighting
    // above): exterior lit batches of M2 doodads, creatures and WMO exteriors take the sun, its cast and contact shadows,
    // the ambient and environment light and Bevy's point lights through `apply_pbr_lighting`, as the ground (terrain.wesl)
    // and our glTF props do. Texture combiners, animation, alpha and fog are unchanged; only the light sum is swapped.
    // On the linear HDR frame (row 20.y) the albedo is decoded, lit in linear light and encoded once, unclamped, for the
    // fog below and the exit decode. Unlit, additive, Mod/Mod2x, interior, rig and UI-booth batches keep the old law
    // (the booth buffer keeps `sh_c16.w` zero).
    @if(!WOW_CAMERA_NORMAL) {
        let pbr_gain = wow_light.points[510].x;
        let blend_bits = u32(m.clutter_fade.z) & (4u | 128u | 256u);
        let unified = is_wmo && m.wmo_unified.w > 0.5;
        if (pbr_gain > 0.0 && wow_light.sh_c16.w > 0.5 && !is_emissive && !is_interior && !is_rig && !unified
                && blend_bits == 0u) {
            var pa = albedo * inst_tint;
            @if(VERTEX_COLORS) if (is_wmo) {
                pa = base.rgb * m.tint.rgb; // the MOCV fold stays on as baked occlusion
            }
            let wet_p = select(0.0, clamp(wow_light.point_count.z - 1.0, 0.0, 1.0), wow_light.point_count.z > 0.5);
            pa *= 1.0 - 0.20 * wet_p;
            let lin_p = linear_frame_on();
            var pin = pbr_input;
            pin.material.base_color = vec4<f32>(select(pa, frame_rgb(pa), lin_p), base_color.a);
            pin.material.metallic = 0.0;
            pin.material.perceptual_roughness = mix(0.85, 0.45, wet_p);
            pin.material.reflectance = vec3<f32>(mix(0.2, 0.35, wet_p));
            pin.material.emissive = vec4<f32>(0.0);
            pin.world_normal = n_lit;
            pin.N = n_lit;
            var pl = max(apply_pbr_lighting(pin).rgb, vec3<f32>(0.0));
            if (lin_p) {
                pl = select(1.055 * pow(pl, vec3<f32>(1.0 / 2.4)) - vec3<f32>(0.055), pl * 12.92, pl <= vec3<f32>(0.0031308));
            }
            // The hover/target highlight and the WMO window night glow still add in gamma, as above.
            lit_rgb = pl * pbr_gain + pa * (highlight + sidn_e);
        }
    }
    var rgb = select(lit_rgb, unlit_rgb, is_emissive) + stage_add;
    if (is_wmo && m.wmo_unified.w > 0.5) {
        rgb = base.rgb * in.unified_light;
    }
    // An M2 Mod or Mod2x batch draws the bare texel: the reference zeroes its tint·M2Color term and
    // forces the primary colour to the blend identity (`0x70c507`/`0x70c5b8`), so neither the
    // animated M2Color nor the body tint reaches it. Its alpha still does, through the lerp below.
    let is_mod = (u32(m.clutter_fade.z) & 128u) != 0u;
    let is_mod2x = (u32(m.clutter_fade.z) & 256u) != 0u;
    if ((is_mod || is_mod2x) && !is_wmo) {
        rgb = base.rgb;
    }

    // Linear fog by planar eye depth, as in terrain.wgsl. Per-batch colour policy (`clutter_fade.z`
    // bits 4-6, the M2 state setter `0x70baf0`): 0 scene, 1 black (additive), 2 white (Mod),
    // 3 grey (Mod2x), 4 unfogged (render flag 0x02). Tag bit 30, not the static `model_flags.z`,
    // selects the interior triple: WMO content by the per-group `[0xca7f00]` gate on the pushes
    // `0x6b5190`/`0x6b62e0`, an entity M2 by its node's classification (`0x71c110`, `[node+0xc]`).
    var fog_color = wow_light.fog_color;
    var fog_span = wow_light.fog_params.xy;
    if (interior_fogged) {
        fog_color = wow_light.wmo_fog_color;
        fog_span = wow_light.wmo_fog_params.xy;
    }
    let fog_policy = (u32(m.clutter_fade.z) >> 4u) & 7u;
    if (fog_color.w > 0.5 && fog_policy != 4u) {
        let eye_z = -(view.view_from_world * vec4<f32>(in.world_position.xyz, 1.0)).z;
        let denom = max(fog_span.y - fog_span.x, 0.001);
        var factor = clamp((fog_span.y - eye_z) / denom, 0.0, 1.0);
        // Plus only: gentle radial atmospheric perspective with bounded height density and
        // smooth horizon convergence to 0.0 at fog_end.
        if (wow_light.fog_params.z > 0.5) {
            let ray = in.world_position.xyz - view.world_position.xyz;
            let distance = length(ray);
            let midpoint_y = 0.5 * (in.world_position.xyz.y + view.world_position.y);
            let density = exp(clamp(-wow_light.wmo_fog_params.w * (midpoint_y - wow_light.wmo_fog_params.z), -0.45, 0.45));
            let t = clamp((distance - fog_span.x) / denom, 0.0, 1.0);
            let horizon_fade = 1.0 - smoothstep(0.70, 1.0, t);
            factor = clamp(exp(-t * 1.65 * density) * horizon_fade, 0.0, 1.0);
        }
        if (!interior_fogged) { factor *= classic_haze(in.world_position.xyz); }
        var fog_rgb = fog_color.xyz;
        // Same mid-distance haze tint as the ground (terrain.wgsl, painted maps): with the ground warm and the trees
        // on it fogged blue, crowns at 200 to 300 yd read paler than the hill behind them (lab farface-9).
        if (!interior_fogged && wow_light.point_count.z > 0.5) {
            let hd = length(in.world_position.xyz - view.world_position.xyz);
            let fl = dot(fog_rgb, vec3<f32>(0.30, 0.55, 0.15));
            let warm = mix(fog_rgb, vec3<f32>(fl) * vec3<f32>(0.90, 1.0, 1.10), 0.55);
            // Aerial perspective, as the ground (terrain.wgsl): a warm (dusk) fog leans to a cool blue-violet grey with distance.
            let warmth = clamp((fog_rgb.r - fog_rgb.b) * 2.2, 0.0, 1.0);
            let cool = vec3<f32>(fl) * vec3<f32>(0.86, 0.95, 1.22);
            let far_rgb = mix(fog_rgb, cool, 0.55 * warmth);
            fog_rgb = mix(warm, far_rgb, smoothstep(300.0, 650.0, hd));
            fog_rgb = mix(fog_rgb, mix(fog_rgb, cool, 0.5 * warmth), smoothstep(150.0, 300.0, hd) * (1.0 - smoothstep(300.0, 650.0, hd)));
        }
        if (fog_policy == 1u) { fog_rgb = vec3<f32>(0.0); }
        else if (fog_policy == 2u) { fog_rgb = vec3<f32>(1.0); }
        else if (fog_policy == 3u) { fog_rgb = vec3<f32>(0.50196078); }
        rgb = mix(fog_rgb, rgb, factor);
    }

    @if(WOW_CAMERA_EXCLUDE) discard;
    var out: WowFragOut;
    // Output alpha is tex × fade. Opaque intent (`clutter_fade.z` bit 3) pins it to 1: a no-op
    // under correct pipeline state, and a guard for macOS/Metal with an extra camera, where an
    // opaque draw can bind a blending pipeline and show the BLP's garbage alpha.
    let opaque_intent = (u32(m.clutter_fade.z) & 8u) != 0u;
    // Additive (`clutter_fade.z` bit 2, the bit `specialize` keys the (ONE, ONE) blend on): the
    // alpha weight folds into the colour here, in gamma, as the reference weights its source.
    let is_additive = (u32(m.clutter_fade.z) & 4u) != 0u;
    var out_rgb = rgb;
    if (is_additive) {
        // Decode before the weight: the linear lane sums linear light, `decode(rgb) × α`.
        out_rgb = frame_rgb(out_rgb) * faded_alpha;
    }
    // Mod (bit 7) and Mod2x (bit 8) read no source alpha, so the fade rides the colour as in the
    // reference: texenv preset 5, `mix(prev.rgb, tex.rgb, prev.a)`, with the primary colour forced
    // to the blend identity (white, or 0.5 grey for Mod2x) and prev.a the instance alpha. The fog
    // above commutes with this because its white and grey are that identity.
    if (is_mod || is_mod2x) {
        let identity = select(vec3<f32>(1.0), vec3<f32>(0.5), is_mod2x);
        out_rgb = mix(identity, out_rgb, obj_fade);
    }
    // The linear lane: a Mod multiplier decodes as itself (power law), a Mod2x one through its
    // doubling; every other blend decodes its colour. The additive arm decoded above.
    if (is_mod2x) {
        out_rgb = frame_rgb_mod2x(out_rgb);
    } else if (!is_additive) {
        out_rgb = frame_rgb(out_rgb);
    }
    // Raw gamma out: blending happens in gamma like the reference's byte framebuffer; the frame
    // decodes once, in the FFXGlow combine.
    @if(WOW_CAMERA_NORMAL) out.color = vec4<f32>(wow_normalize(in.world_normal) * 0.5 + vec3<f32>(0.5), 1.0);
    // Bevy's `calculate_motion_vector` (pbr_prepass_functions), unjittered clip-space delta in UV units.
    @if(WOW_CAMERA_MOTION) {
        let clip_now = view.unjittered_clip_from_world * in.world_position;
        let clip_prev = previous_view_uniforms.unjittered_clip_from_world * in.previous_world_position;
        out.motion_vector = (clip_now.xy / clip_now.w - clip_prev.xy / clip_prev.w) * vec2<f32>(0.5, -0.5);
    }
    @if(!WOW_CAMERA_NORMAL) out.color = vec4<f32>(out_rgb, select(faded_alpha, 1.0, opaque_intent));
    return out;
}
