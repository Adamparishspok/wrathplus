
// Terrain splat shader: a custom vertex and fragment stage on Bevy's StandardMaterial. Blends up to
// four tiled layers by a per-chunk alpha map (eight on our own chunks: see "Layers 4 to 7" below and
// the lab's docs/terrain-paint-layers.md), lit as the reference's fixed-function terrain:
//   diffuse  = clamp(ambient (row 1) + diffuse (row 0)·max(N·L, 0) + Σ point·att·N·L), evaluated
//     and clamped per vertex (GL T&L), Gouraud-interpolated, modulated 1× into the texture;
//   specular = clamp(row 9 · max(N·H, 0)^20) per vertex (local viewer), times the sheen mask (the
//     `_s` texture's per-texel alpha, blended like the colour), added after the modulate.
// Evaluated per pixel, or unmasked, the near-white row 9 would wash lit ground to cream.
//
// Bevy's `VertexOutput` has no slot for the interpolated specular, so the vertex transform and IO
// struct are our own and `main_pass_post_lighting_processing` is dropped; fog is in-shader.

// Round 4: soft shadows whose penumbra grows with the gap between the caster and the receiver (PCSS), using only the stock
// comparison sampler (Bevy's own PCSS needs extra samplers, past Metal's 16 per stage on these materials). Eight depth loads
// find the average blocker, its distance along the light gives the penumbra (a crisp edge at a character's feet, a soft one
// at its head), then twelve rotated compare taps filter that radius. No blocker nearby: lit, one path.
@if(SCREEN_SPACE_AMBIENT_OCCLUSION) import bevy_pbr::render::mesh_view_bindings::screen_space_ambient_occlusion_texture;
import bevy_pbr::render::mesh_functions;
import bevy_pbr::render::pbr_types::pbr_input_new;
import bevy_pbr::render::pbr_functions::apply_pbr_lighting;
import bevy_pbr::render::forward_io::Vertex;
import bevy_pbr::render::view_transformations::position_world_to_clip;
import bevy_pbr::render::mesh_view_bindings::view;
import bevy_pbr::render::mesh_view_bindings::lights;
import bevy_pbr::render::mesh_view_bindings::globals;
import bevy_pbr::render::shadows::fetch_directional_shadow;
import bevy_pbr::render::mesh_bindings::mesh;
import bevy_pbr::render::mesh_types::MESH_FLAGS_SHADOW_RECEIVER_BIT;
import bevy_pbr::render::mesh_view_types::DIRECTIONAL_LIGHT_FLAGS_SHADOWS_ENABLED_BIT;
import bevy_pbr::render::shadows::get_cascade_index;
import bevy_pbr::render::shadows::world_to_directional_light_local;
import bevy_pbr::render::mesh_view_bindings::directional_shadow_textures;
import bevy_pbr::render::mesh_view_bindings::directional_shadow_textures_comparison_sampler;
@if(CONTACT_SHADOWS && DEPTH_PREPASS) import bevy_pbr::render::pbr_functions::calculate_contact_shadow;
@if(CONTACT_SHADOWS && DEPTH_PREPASS) import bevy_pbr::render::mesh_view_bindings::contact_shadows_settings;
@if(CONTACT_SHADOWS && DEPTH_PREPASS) import bevy_pbr::render::mesh_view_types::DIRECTIONAL_LIGHT_FLAGS_CONTACT_SHADOWS_ENABLED_BIT;

const SOFT_D3D: array<vec2<f32>, 8> = array(
    vec2(0.125, -0.375), vec2(-0.125, 0.375), vec2(0.625, 0.125), vec2(-0.375, -0.625),
    vec2(-0.625, 0.625), vec2(-0.875, -0.125), vec2(0.375, 0.875), vec2(0.875, -0.875),
);
const SOFT_LIGHT: f32 = 0.085;   // penumbra yards per yard of blocker distance
const SOFT_SEARCH_YD: f32 = 0.34; // blocker search radius, yards

fn soft_cascade(light_id: u32, ci: u32, frag_position: vec4<f32>, n: vec3<f32>) -> f32 {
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

fn soft_directional_shadow(light_id: u32, frag_position: vec4<f32>, n: vec3<f32>, view_z: f32) -> f32 {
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

@group(constants::MATERIAL_BIND_GROUP) @binding(100) var layer_array: texture_2d_array<f32>;
@group(constants::MATERIAL_BIND_GROUP) @binding(104) var alpha_array: texture_2d_array<f32>;
@group(constants::MATERIAL_BIND_GROUP) @binding(105) var splat_samp: sampler;
@group(constants::MATERIAL_BIND_GROUP) @binding(110) var shadow_array: texture_2d_array<f32>;
// Ground PBR maps (`ground_pbr.rs`), two slices per ground layer i: 2i = (normal.xy, height, 1),
// 2i+1 = (occlusion, roughness, has-maps flag, 1). Read only when `t.params.y > 0.5`.
@group(constants::MATERIAL_BIND_GROUP) @binding(111) var pbr_array: texture_2d_array<f32>;

// Per-tile Vec4 uniforms, packed into one buffer (binding 106); the field order must match the Rust
// `TerrainExtension`. params.x = layer tiling factor; params.y = 1 when `pbr_array` is real; z the cliff rock's
// layer (0 = none); w the debug view (`WOW_TERRAIN_DEBUG`: 1 slope, 2 fog, 3 layers; 0 off).
struct TerrainParams {
    params: vec4<f32>,
    // Ground PBR look tuning (`ground_pbr::tune`): x relief gain, y blend contrast, z far mix, w albedo contrast.
    tune: vec4<f32>,
    // x albedo saturation; y, z the steep re-projection's start and full slope in degrees (0 = the stock 38.7 and
    // 56.6); w how early the top-down sample drops out inside that band (0 = stock, 1 = almost at once).
    tune2: vec4<f32>,
};
@group(constants::MATERIAL_BIND_GROUP) @binding(106) var<uniform> t: TerrainParams;

// The shared global light (`lighting::global_light`), updated in place once a frame; this mirrors
// its row layout, which must match.
struct WowLight {
    light_ambient: vec4<f32>, // rgb = row 1 ambient; w = Mod2x scale (×1).
    light_diffuse: vec4<f32>, // rgb = row 0 sun diffuse; w = clamp-light flag (>0.5 ⇒ saturate).
    light_sun: vec4<f32>,     // xyz = world-space sun travel direction (to-light = −xyz); w unused.
    light_spec: vec4<f32>,    // rgb = row 9 specular color; w = shininess (20). rgb == 0 disables.
    fog_color: vec4<f32>,     // rgb = row 7 fog (raw, gamma 0..1); w = enable (>0.5 ⇒ blend).
    fog_params: vec4<f32>,    // x = fog_start yd; y = fog_end yd; z unused; w = farclip wall.
    _sh: array<vec4<f32>, 6>, // rows 6-11: model SH coefficients, unread by terrain.
    sh_c16: vec4<f32>,        // row 12: xyz = the models' c16 quad band; w free.
    _water: array<vec4<f32>, 4>, // rows 13-16: liquid swatches, unread by terrain.
    grade: vec4<f32>,         // row 17: reserved, layout only.
    _wmo_fog_color: vec4<f32>, // row 18: interior fog, unread by terrain.
    wmo_fog_params: vec4<f32>, // row 19: xy interior span; zw Plus height base/falloff.
    // The dynamic point-light table (`global_light::build_light_data`): row 20 `.x` = live count,
    // then two rows per light, `[pos.xyz, range]` and `[rgb, 0]`.
    point_count: vec4<f32>,
    points: array<vec4<f32>, 512>,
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

// The vertex-to-fragment payload; `specular` is clamped per vertex, then Gouraud-interpolated.
struct TerrainVsOut {
    @builtin(position) clip_position: vec4<f32>,
    @location(0) world_position: vec4<f32>,
    @location(2) uv: vec2<f32>,
    @location(3) uv_b: vec2<f32>,
    @location(4) color: vec4<f32>,
    @location(5) specular: vec3<f32>,
    // The Gouraud diffuse, summed and clamped per vertex as GL T&L does: an over-gamut light (a
    // carried torch is (1.4, 0.87, 0.40)) saturates one vertex and falls off linearly from it,
    // where clamping per pixel would pin a wide plateau at white.
    @location(6) primary: vec3<f32>,
    @location(7) world_normal: vec3<f32>,
    @location(8) sun: vec3<f32>,
    @location(9) non_sun: vec3<f32>,
    @location(10) @interpolate(flat) instance_index: u32,
    // Vertex tint (ADT MCCV), 1.0 = neutral.
    @location(11) tint: vec3<f32>,
    // Layers 4 to 7 of an 8-layer chunk as layer-array index + 1 (0 = none), carried in the mesh's TANGENT
    // slot (terrain has no tangent use). Only a mesh holding such a chunk has the attribute, so every other
    // terrain mesh compiles without this and draws exactly as before.
    @if(VERTEX_TANGENTS) @location(12) @interpolate(flat) hi_layers: vec4<f32>,
}

// Terrain's point-light candidacy half-width (yd): `w + 10`, `w` being the chunk's bounding-sphere
// radius `sqrt(2·16.666666² + (zExtent/2)²)`, 23.570166 on flat ground (constant at `0x68dfac`).
// This takes the flat `w` everywhere, so steep chunks gather slightly narrower than the reference;
// the lights that differ are 33 yd out or more, where att ≈ 0.02.
const TERRAIN_REACH: f32 = 33.570166;

// The dynamic point-light term. 12340 gathers the four nearest point lights by squared distance to
// the receiving unit (`0x834f60`) and seats GL slots 1-3 from the farthest down (`0x8353d0`), so
// four candidates drop the nearest; terrain's unit is the MCNK chunk, so `anchor` is its cell
// centre. Candidacy is a 20-yd spatial-hash sweep (`0x81e400`, cell scale 0.05) over
// `[floor((c - w - 10)/20), floor((c + w + 10)/20)]`, a Chebyshev box (`w` is `chunk+0x68`,
// copied at `0x71bc47`) of half-width `w + 10`, at least `TERRAIN_REACH`. A committed light is
// diffuse only (the ambient and specular slots are zeroed at `0x71c7e3`), falls off as
// `1/(0.7·d + 0.03·d²)` on the vertex normal, and has no distance cutoff. The M2 lane in
// wow_model.wgsl uses the packed per-light range: the lanes differ on purpose.
fn point_light_sum(P: vec3<f32>, N: vec3<f32>, anchor: vec3<f32>) -> vec3<f32> {
    let count = u32(wow_light.point_count.x);
    var sel = array<u32, 4>(0u, 0u, 0u, 0u);
    var sd = array<f32, 4>(1e30, 1e30, 1e30, 1e30);
    var n = 0u;
    for (var i = 0u; i < count; i = i + 1u) {
        let pos_range = wow_light.points[2u * i];
        let dv = pos_range.xyz - anchor;
        let d2 = dot(dv, dv);
        // The hash sweep is horizontal (the grid keys on WoW x/y = Bevy z/x) and has no vertical
        // bound; ranking below is the full 3-D distance, as `0x71bf90` does.
        if (max(abs(dv.x), abs(dv.z)) > TERRAIN_REACH) {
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
    // All four gathered lights are summed. The reference seats only three and drops the NEAREST of four,
    // which left a lit fire's own ground dark wherever three other lamps stood within reach of its chunk
    // centre (map 451, 266.5 220.2: docs/proof-1206/night-road-slope-light-1).
    for (var s = 0u; s < n; s = s + 1u) {
        let pos_range = wow_light.points[2u * sel[s]];
        let to_light = pos_range.xyz - P;
        let d = length(to_light);
        // Our own lanterns and braziers (range < 20) fade out smoothly at their range: a warm pool on the ground, not a
        // wash 30 yd wide (WoW torches carry range 48 and keep the reference's no-cutoff falloff).
        let q = d / max(pos_range.w, 1e-3);
        let pool = select(1.0, 1.7 * pow(clamp(1.0 - q * q, 0.0, 1.0), 2.0), pos_range.w < 20.0);
        let atten = pool / (0.7 * d + 0.03 * d * d);
        let nl = max(dot(N, to_light / max(d, 1e-4)), 0.0);
        sum += wow_light.points[2u * sel[s] + 1u].rgb * (atten * nl);
    }
    return sum;
}

// The MCNK chunk cell centre under a world point: the reference's light anchor, the chunk's world
// AABB centre `CMapChunk+0x5c..0x64` (written by `0x6b0e50`). The grid is fixed world-wide (chunk
// 533.33333/16 yd, half-extent 32 tiles) and symmetric, and WoW x/y are Bevy −z/−x, so snapping
// Bevy x/z lands on the same cells; wow_model.wgsl mirrors it for clutter.
// The anchor height is the vertex's own y, not the chunk's mid-height `(minH + maxH)/2`, so on
// relief one chunk's vertices can select different lights: the per-chunk constant is not plumbed
// to the vertex stage. On flat ground the two agree.
fn mcnk_cell_anchor(P: vec3<f32>) -> vec3<f32> {
    let cell = 533.33333 / 16.0;
    let half = 32.0 * 533.33333;
    let ix = floor((half + P.x) / cell);
    let iz = floor((half + P.z) / cell);
    return vec3<f32>((ix + 0.5) * cell - half, P.y, (iz + 0.5) * cell - half);
}

@vertex
fn vertex(in: Vertex) -> TerrainVsOut {
    var out: TerrainVsOut;
    let world_from_local = mesh_functions::get_world_from_local(in.instance_index);
    out.world_position =
        mesh_functions::mesh_position_local_to_world(world_from_local, vec4<f32>(in.position, 1.0));
    out.clip_position = position_world_to_clip(out.world_position.xyz);
    let world_normal = mesh_functions::mesh_normal_local_to_world(in.normal, in.instance_index);
    out.uv = in.uv;
    out.uv_b = in.uv_b;
    // A tinted vertex packs its tint above the layer index: index + 1024 * (tint byte + 1); 0 = no tint.
    let packed = floor(in.color.xyz / 1024.0);
    out.color = vec4<f32>(in.color.xyz - packed * 1024.0, in.color.w);
    out.tint = select((packed - vec3<f32>(1.0)) / 127.0, vec3<f32>(1.0), packed < vec3<f32>(0.5));
    @if(VERTEX_TANGENTS) out.hi_layers = in.tangent;

    // Sun specular per vertex: white material, row-9 colour, shininess `light_spec.w` (20), local
    // viewer; clamped here, then Gouraud-interpolated.
    let n = normalize(world_normal);
    let l = -normalize(wow_light.light_sun.xyz); // to-light (the sun travels along +light_sun)
    let v = normalize(view.world_position.xyz - out.world_position.xyz); // to-eye (local viewer)
    let h = normalize(l + v);
    let ndoth = max(dot(n, h), 0.0);
    out.specular = clamp(wow_light.light_spec.rgb * pow(ndoth, wow_light.light_spec.w), vec3<f32>(0.0), vec3<f32>(1.0));

    // The whole diffuse sum on the MCNR normal, clamped per vertex: ambient, sun N·L, and the
    // chunk's three nearest point lights with their over-gamut colours raw.
    let ndotl = max(dot(n, l), 0.0);
    let points = point_light_sum(out.world_position.xyz, n, mcnk_cell_anchor(out.world_position.xyz));
    // Only Plus reads these separated terms; Classic retains its original clamp/interpolation.
    out.instance_index = in.instance_index;
    out.world_normal = n;
    out.sun = wow_light.light_diffuse.rgb * ndotl;
    let amb_h = l2_hemi(wow_light.light_ambient.rgb, n);
    out.non_sun = amb_h + points;
    out.primary = clamp(
        amb_h + wow_light.light_diffuse.rgb * ndotl + points,
        vec3<f32>(0.0),
        vec3<f32>(1.0),
    );
    return out;
}

// Cheap value noise for the steep-face macro variation (painted lane).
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

// Wetness (row 20.z = 1 + wet, rain only): value noise for the puddle mask.
fn wet_hash(p: vec2<f32>) -> f32 {
    return fract(sin(dot(p, vec2<f32>(127.1, 311.7))) * 43758.5453);
}
fn wet_noise(p: vec2<f32>) -> f32 {
    let i = floor(p);
    let f = fract(p);
    let u = f * f * (3.0 - 2.0 * f);
    return mix(mix(wet_hash(i), wet_hash(i + vec2<f32>(1.0, 0.0)), u.x),
               mix(wet_hash(i + vec2<f32>(0.0, 1.0)), wet_hash(i + vec2<f32>(1.0, 1.0)), u.x), u.y);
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

// Ground PBR lane tuning. Layer weights are sharpened by the maps' height: w_i * exp(K * (h_i - 0.5)).
const PBR_ACTIVE: f32 = 0.002;      // a layer lighter than this is skipped (no map taps)
const PBR_FAR_NEAR: f32 = 16.0;     // yd: the large rotated second albedo sample starts here
const PBR_FAR_FULL: f32 = 70.0;     // yd: and is fully in by here
const PBR_FAR_SCALE: f32 = 0.29;    // its tiling relative to the near one

@fragment
fn fragment(in: TerrainVsOut) -> @location(0) vec4<f32> {
    // The far-clip wall: the reference clips the detailed world per pixel at its far plane
    // (`farclip`, about 777 yd). Discard beyond `fog_params.w` (0 disables) on planar eye-Z.
    if (wow_light.fog_params.w > 0.0) {
        let clip_z = -(view.view_from_world * vec4<f32>(in.world_position.xyz, 1.0)).z;
        if (clip_z > wow_light.fog_params.w) {
            discard;
        }
    }

    // Per-chunk array indices baked per vertex, COLOR the 4 layers and UV1.x the alpha; constant
    // across a chunk, so they interpolate back to the integer.
    let li = vec4<i32>(round(in.color));
    let ai = i32(round(in.uv_b.x));

    let tiled = in.uv * t.params.x;
    // `.a` is the `_s` texture's sheen mask, 0 without an `_s`. `view.mip_bias` undoes the coarser
    // mip a render scale below 1 picks; the alpha and shadow arrays have one mip, so only the
    // layers take it.
    let s0 = textureSampleBias(layer_array, splat_samp, tiled, li.x, view.mip_bias);
    let s1 = textureSampleBias(layer_array, splat_samp, tiled, li.y, view.mip_bias);
    let s2 = textureSampleBias(layer_array, splat_samp, tiled, li.z, view.mip_bias);
    let s3 = textureSampleBias(layer_array, splat_samp, tiled, li.w, view.mip_bias);
    // The alpha and shadow maps (one untiled 64² grid per chunk) share the layers' repeat sampler,
    // so a linear footprint at a chunk edge would wrap to the far edge; a half-texel inset clamps.
    let auv = clamp(in.uv, vec2<f32>(0.5 / 64.0), vec2<f32>(1.0 - 0.5 / 64.0));
    let a = textureSample(alpha_array, splat_samp, auv, ai);

    var color = s0.rgb;
    color = mix(color, s1.rgb, a.r);
    color = mix(color, s2.rgb, a.g);
    color = mix(color, s3.rgb, a.b);

    // Layers 4 to 7: the chunk's second alpha slice (right after its first) holds their opacity, R to A, each
    // over everything under it, the same rule as layers 1 to 3. A layer that is 0 at this pixel is never
    // sampled, so a pixel pays only for the layers showing at it (explicit-gradient samples: non-uniform flow).
    @if(VERTEX_TANGENTS) let hid = vec4<i32>(round(in.hi_layers)) - vec4<i32>(1);
    @if(VERTEX_TANGENTS) let hbias = exp2(view.mip_bias);
    @if(VERTEX_TANGENTS) let hgx = dpdx(tiled) * hbias;
    @if(VERTEX_TANGENTS) let hgy = dpdy(tiled) * hbias;
    @if(VERTEX_TANGENTS) var ha = vec4<f32>(0.0);
    @if(VERTEX_TANGENTS) var hs = array<vec4<f32>, 4>(vec4<f32>(0.0), vec4<f32>(0.0), vec4<f32>(0.0), vec4<f32>(0.0));
    @if(VERTEX_TANGENTS) if (hid.x >= 0) {
        ha = textureSampleLevel(alpha_array, splat_samp, auv, ai + 1, 0.0);
        ha = select(vec4<f32>(0.0), ha, hid >= vec4<i32>(0));
    }
    @if(VERTEX_TANGENTS) for (var k = 0; k < 4; k++) {
        if (ha[k] > 0.0) {
            hs[k] = textureSampleGrad(layer_array, splat_samp, tiled, hid[k], hgx, hgy);
            color = mix(color, hs[k].rgb, ha[k]);
        }
    }

    // Steep faces: the chunk's planar UVs stretch a texel down a cliff, so past ~45 degrees the
    // same splat is re-sampled projected sideways (two axes, blended by the normal) at the layer's
    // own yards-per-repeat. Sampled unconditionally: implicit-derivative samples need uniform flow.
    let wn = normalize(in.world_normal);
    // Painted lane only (row 20.z, the lab's look): Classic keeps the reference's planar mapping.
    // Live `[terrain] steep_start / steep_full` (degrees from flat; the stock 0.78 and 0.55 are 38.7 and 56.6 degrees).
    var cos_start = 0.78;
    var cos_full = 0.55;
    if t.tune2.y > 0.0 && t.tune2.z > 0.0 {
        cos_start = cos(radians(t.tune2.y));
        cos_full = min(cos(radians(t.tune2.z)), cos_start - 0.01);
    }
    var steep = select(0.0, 1.0 - smoothstep(cos_full, cos_start, abs(wn.y)), wow_light.point_count.z > 0.5);
    // Slope blend with real rock (render lane round 2, ChatGPT PS16 terrain 4.3): `params.z` is the cliff rock's layer
    // (appended to every tile by the loader; 0 = none, the old steep path below). Grass stays on the flats; a transition band
    // (about 18 to 33 degrees) goes to warm scree and dirt, broken by noise so it never draws a contour line; past about 33
    // degrees it is the cliff tile projected triplanar in world space (the grain never stretches down a face), with its normal
    // map lit and a slow macro bank so a smooth slope reads as a rock face.
    let cliff_i = i32(round(t.params.z));
    let wp_r = in.world_position.xyz;
    var rock_w = 0.0;
    var scree_w = 0.0;
    var rock_n = wn;
    var rock_ao = 1.0;
    if (cliff_i > 0 && wow_light.point_count.z > 0.5) {
        let nj = (tp_noise(wp_r.xz / 9.0 + vec2<f32>(wp_r.y * 0.11, 3.0)) - 0.5) * 0.17
               + (tp_noise(wp_r.xz / 2.3 + vec2<f32>(5.0, wp_r.y * 0.3)) - 0.5) * 0.06;
        let ny = abs(wn.y) + nj;
        // The bands follow the live `[terrain] steep_start / steep_full` (2026-12-12, terrain-paint lane: the rock path had
        // its own fixed numbers, so tuning the slope moved nothing on any tile with cliff rock). Stock (zeros): scree from
        // about 33 to 59 degrees, rock from 57 to 72, as before. Tuned: scree from start - 5.7 to full + 2.1, rock from
        // full + 0.4 to full + 15.9 (the same offsets around the stock 38.7 / 56.6).
        var scree_lo = 0.84;
        var scree_hi = 0.52;
        var rock_lo = 0.30;
        var rock_hi = 0.54;
        if t.tune2.y > 0.0 && t.tune2.z > 0.0 {
            let s0d = t.tune2.y;
            let s1d = max(t.tune2.z, s0d + 2.0);
            scree_lo = cos(radians(clamp(s0d - 5.7, 5.0, 80.0)));
            scree_hi = cos(radians(clamp(s1d + 2.1, 8.0, 85.0)));
            rock_hi = cos(radians(clamp(s1d + 0.4, 8.0, 85.0)));
            rock_lo = cos(radians(clamp(s1d + 15.9, 10.0, 88.0)));
        }
        rock_w = 1.0 - smoothstep(rock_lo, rock_hi, ny);
        scree_w = smoothstep(scree_lo, scree_hi, ny) * (1.0 - rock_w) * 0.5;
        steep = max(steep, rock_w);
    }
    // `[terrain] steep_planar_cut`: the colour leaves the top-down sample (stretched down the slope, so a blurry
    // low mip) earlier in the band than the lighting terms do. 0 keeps the stock even cross-fade.
    let steep_col = clamp(steep / (1.0 - 0.9 * clamp(t.tune2.w, 0.0, 1.0)), 0.0, 1.0);
    // 0.45x: the cliff rock at the flat layer's repeat reads as a brick grid from the lake (hero shot F0).
    let tpy = 0.45 * t.params.x / (533.33333 / 16.0);
    let wp = in.world_position.xyz;

    // Ground PBR lane (WOW_NO_PBR_GROUND=1 or no matching maps: params.y == 0, nothing below runs).
    var pbr_ao = 1.0;
    var pbr_gloss = 0.0;
    var pbr_relief = 0.0;
    var pbr_spec_n = wn;
    if (t.params.y > 0.5) {
        let dist = length(wp - view.world_position.xyz);
        let bias_k = exp2(view.mip_bias);
        let gdx = dpdx(tiled) * bias_k;
        let gdy = dpdy(tiled) * bias_k;
        let w3 = a.b;
        let w2 = (1.0 - a.b) * a.g;
        let w1 = (1.0 - a.b) * (1.0 - a.g) * a.r;
        let w0 = (1.0 - a.b) * (1.0 - a.g) * (1.0 - a.r);
        var ws = array<f32, 8>(w0, w1, w2, w3, 0.0, 0.0, 0.0, 0.0);
        var ss = array<vec3<f32>, 8>(s0.rgb, s1.rgb, s2.rgb, s3.rgb, vec3<f32>(0.0), vec3<f32>(0.0), vec3<f32>(0.0), vec3<f32>(0.0));
        var lis = array<i32, 8>(li.x, li.y, li.z, li.w, 0, 0, 0, 0);
        var nl = 4;
        // Layers 4 to 7 cover what is under them: the first four keep what those leave.
        @if(VERTEX_TANGENTS) let keep_lo = (1.0 - ha.x) * (1.0 - ha.y) * (1.0 - ha.z) * (1.0 - ha.w);
        @if(VERTEX_TANGENTS) for (var k = 0; k < 4; k++) {
            ws[k] = ws[k] * keep_lo;
        }
        @if(VERTEX_TANGENTS) ws[4] = ha.x * (1.0 - ha.y) * (1.0 - ha.z) * (1.0 - ha.w);
        @if(VERTEX_TANGENTS) ws[5] = ha.y * (1.0 - ha.z) * (1.0 - ha.w);
        @if(VERTEX_TANGENTS) ws[6] = ha.z * (1.0 - ha.w);
        @if(VERTEX_TANGENTS) ws[7] = ha.w;
        @if(VERTEX_TANGENTS) for (var k = 0; k < 4; k++) {
            ss[4 + k] = hs[k].rgb;
            lis[4 + k] = max(hid[k], 0);
        }
        @if(VERTEX_TANGENTS) nl = 8;
        // Anti-repeat: a larger, rotated second sample fades in with distance (matched layers only).
        let far_f = smoothstep(PBR_FAR_NEAR, PBR_FAR_FULL, dist) * t.tune.z;
        let rot = mat2x2<f32>(vec2<f32>(0.8, 0.6), vec2<f32>(-0.6, 0.8));
        var csum = vec3<f32>(0.0);
        var bsum = 0.0;
        var nxy = vec2<f32>(0.0);
        var aosum = 0.0;
        var glsum = 0.0;
        for (var k = 0; k < nl; k++) {
            let w = ws[k];
            if (w > PBR_ACTIVE) {
                let m1 = textureSampleLevel(pbr_array, splat_samp, vec2<f32>(0.5), lis[k] * 2 + 1, 9.0); // flag and tile multiplier are flat: the smallest mip is enough
                let flag = m1.b;
                // Per-material tiling multiplier rides slice 1's alpha (64/255 = 1x); matched layers only.
                let mul = select(1.0, m1.a * (255.0 / 64.0), flag > 0.5);
                let uvk = tiled * mul;
                let gxk = gdx * mul;
                let gyk = gdy * mul;
                let m0 = textureSampleGrad(pbr_array, splat_samp, uvk, lis[k] * 2, gxk, gyk);
                let mk1 = textureSampleGrad(pbr_array, splat_samp, uvk, lis[k] * 2 + 1, gxk, gyk);
                let h = mix(0.5, m0.b, flag);
                let b = w * exp(t.tune.y * 14.0 * (h - 0.5));
                var c = ss[k];
                if (flag > 0.5 && mul != 1.0) {
                    c = textureSampleGrad(layer_array, splat_samp, uvk, lis[k], gxk, gyk).rgb;
                }
                if (flag > 0.5 && far_f > 0.001) {
                    let cf = textureSampleGrad(layer_array, splat_samp, rot * uvk * PBR_FAR_SCALE + vec2<f32>(0.37, 0.71), lis[k], rot * gxk * PBR_FAR_SCALE, rot * gyk * PBR_FAR_SCALE).rgb;
                    c = mix(c, cf, far_f);
                }
                csum += c * b;
                bsum += b;
                nxy += (m0.rg * 2.0 - 1.0) * (b * flag);
                aosum += mix(1.0, mk1.r, flag) * b;
                glsum += (1.0 - mk1.g) * (b * flag);
            }
        }
        let inv_b = 1.0 / max(bsum, 1e-5);
        color = csum * inv_b;
        // Albedo trims (contrast about mid grey, saturation about luma); 1.0 = untouched.
        let alum = dot(color, vec3<f32>(0.299, 0.587, 0.114));
        color = (vec3<f32>(alum) + (color - vec3<f32>(alum)) * t.tune2.x - vec3<f32>(0.4)) * t.tune.w + vec3<f32>(0.4);
        pbr_ao = mix(1.0, aosum * inv_b, 0.9);
        pbr_gloss = glsum * inv_b;
        // Detail normal, faded to flat with distance and on steep faces (the triplanar path owns those).
        let nfade = (1.0 - smoothstep(80.0, 260.0, dist)) * (1.0 - steep);
        let txy = nxy * inv_b * nfade;
        let tnz = sqrt(max(1.0 - dot(txy, txy), 0.05));
        // Cotangent frame from the screen derivatives: T along +u, B along +v; the map's +Y is image-up, -v.
        let dp1 = dpdx(wp);
        let dp2 = dpdy(wp);
        let duv1 = dpdx(tiled);
        let duv2 = dpdy(tiled);
        let dp2perp = cross(dp2, wn);
        let dp1perp = cross(wn, dp1);
        var T = dp2perp * duv1.x + dp1perp * duv2.x;
        var B = dp2perp * duv1.y + dp1perp * duv2.y;
        let inv_t = inverseSqrt(max(max(dot(T, T), dot(B, B)), 1e-12));
        T *= inv_t;
        B *= inv_t;
        let pbr_pn = normalize(T * txy.x - B * txy.y + wn * tnz);
        pbr_spec_n = pbr_pn;
        let l_to = -normalize(wow_light.light_sun.xyz);
        pbr_relief = max(dot(pbr_pn, l_to), 0.0) - max(dot(wn, l_to), 0.0);
    }

    // The cliff rock, triplanar (cliff_i > 0: a uniform branch, so the implicit-derivative samples stay valid).
    var rock_col = vec3<f32>(0.0);
    if (cliff_i > 0) {
        let rs = 1.0 / 7.0; // world units per repeat 7 (the material's tile_yd is 8; a touch tighter so the grain is chunky)
        var w3 = pow(abs(wn), vec3<f32>(5.0));
        w3 = w3 / max(w3.x + w3.y + w3.z, 1e-4);
        let uvx = vec2<f32>(wp.z, -wp.y) * rs;
        let uvy = wp.xz * rs;
        let uvz = vec2<f32>(wp.x, -wp.y) * rs;
        let cx_ = textureSampleBias(layer_array, splat_samp, uvx, cliff_i, view.mip_bias).rgb;
        let cy_ = textureSampleBias(layer_array, splat_samp, uvy, cliff_i, view.mip_bias).rgb;
        let cz_ = textureSampleBias(layer_array, splat_samp, uvz, cliff_i, view.mip_bias).rgb;
        rock_col = cx_ * w3.x + cy_ * w3.y + cz_ * w3.z;
        if (rock_w > 0.01 || scree_w > 0.01) {
            // Normal detail and occlusion from the tile's maps (slices 2i, 2i+1), side planes only.
            let nx_ = textureSampleBias(pbr_array, splat_samp, uvx, cliff_i * 2, view.mip_bias);
            let nz_ = textureSampleBias(pbr_array, splat_samp, uvz, cliff_i * 2, view.mip_bias);
            let ny_ = textureSampleBias(pbr_array, splat_samp, uvy, cliff_i * 2, view.mip_bias);
            let ox_ = textureSampleBias(pbr_array, splat_samp, uvx, cliff_i * 2 + 1, view.mip_bias).r;
            let oz_ = textureSampleBias(pbr_array, splat_samp, uvz, cliff_i * 2 + 1, view.mip_bias).r;
            let dx = nx_.rg * 2.0 - 1.0;
            let dz = nz_.rg * 2.0 - 1.0;
            let dy = ny_.rg * 2.0 - 1.0;
            let pert = vec3<f32>(0.0, dx.y, dx.x) * w3.x + vec3<f32>(dy.x, 0.0, -dy.y) * w3.y + vec3<f32>(dz.x, dz.y, 0.0) * w3.z;
            rock_n = normalize(wn + pert * 1.5);
            rock_ao = mix(1.0, (ox_ * w3.x + oz_ * w3.z + w3.y), 0.85);
        }
        // Slow bank of light and dark across the face, plus faint horizontal strata, so one tile never reads as one repeat.
        let bank = 0.78 + 0.44 * tp_noise(vec2<f32>(wp.x + wp.z, wp.y * 1.6) / 31.0)
                 + 0.12 * (tp_noise(vec2<f32>(wp.x * 0.6 + wp.z * 0.8, wp.y * 4.0) / 3.1) - 0.5);
        rock_col = rock_col * bank * vec3<f32>(0.90, 0.86, 0.80);
    }
    let ux = vec2<f32>(wp.z, -wp.y) * tpy;
    let uz = vec2<f32>(wp.x, -wp.y) * tpy;
    var cx = textureSampleBias(layer_array, splat_samp, ux, li.x, view.mip_bias).rgb;
    cx = mix(cx, textureSampleBias(layer_array, splat_samp, ux, li.y, view.mip_bias).rgb, a.r);
    cx = mix(cx, textureSampleBias(layer_array, splat_samp, ux, li.z, view.mip_bias).rgb, a.g);
    cx = mix(cx, textureSampleBias(layer_array, splat_samp, ux, li.w, view.mip_bias).rgb, a.b);
    var cz = textureSampleBias(layer_array, splat_samp, uz, li.x, view.mip_bias).rgb;
    cz = mix(cz, textureSampleBias(layer_array, splat_samp, uz, li.y, view.mip_bias).rgb, a.r);
    cz = mix(cz, textureSampleBias(layer_array, splat_samp, uz, li.z, view.mip_bias).rgb, a.g);
    cz = mix(cz, textureSampleBias(layer_array, splat_samp, uz, li.w, view.mip_bias).rgb, a.b);
    // Layers 4 to 7 on the side projections too, only where they show and only on a slope that uses them.
    @if(VERTEX_TANGENTS) let uxgx = dpdx(ux) * hbias;
    @if(VERTEX_TANGENTS) let uxgy = dpdy(ux) * hbias;
    @if(VERTEX_TANGENTS) let uzgx = dpdx(uz) * hbias;
    @if(VERTEX_TANGENTS) let uzgy = dpdy(uz) * hbias;
    @if(VERTEX_TANGENTS) if (steep_col > 0.0) {
        for (var k = 0; k < 4; k++) {
            if (ha[k] > 0.0) {
                cx = mix(cx, textureSampleGrad(layer_array, splat_samp, ux, hid[k], uxgx, uxgy).rgb, ha[k]);
                cz = mix(cz, textureSampleGrad(layer_array, splat_samp, uz, hid[k], uzgx, uzgy).rgb, ha[k]);
            }
        }
    }
    let side_w = abs(wn.x) / max(abs(wn.x) + abs(wn.z), 1e-4);
    // Slow light/dark banks across the face break the remaining repeat.
    let macro_v = 0.80 + 0.40 * tp_noise(vec2<f32>(wp.x + wp.z, wp.y * 1.7) / 38.0);
    if (cliff_i > 0 && wow_light.point_count.z > 0.5) {
        // Scree: the ground's own colour turned to warm gravel, with flecks of the rock, patchy.
        let patch_n = smoothstep(0.32, 0.68, tp_noise(wp.xz / 1.7 + vec2<f32>(wp.y, 0.0)));
        let gl = dot(color, vec3<f32>(0.299, 0.587, 0.114));
        let gravel = mix(color * vec3<f32>(1.12, 0.98, 0.80) * 0.92, rock_col * vec3<f32>(1.10, 1.00, 0.85), 0.30);
        color = mix(color, gravel, clamp(scree_w * (0.35 + 0.65 * patch_n), 0.0, 0.9));
        // The rock keeps a third of the ground's hue (lichen and moss on the hillside), so a steep green hill is not a grey sheet.
        let gcol = color / max(gl, 0.05);
        // Far faces keep more of the ground's hue (0.4 near, 0.62 by about 240 yd): grass ledges, moss and lichen read
        // at a distance, where the rock's own detail is gone (2026-12-12).
        let hue_k = mix(0.4, 0.62, smoothstep(70.0, 240.0, length(wp - view.world_position.xyz)));
        let rock_t = mix(rock_col, rock_col * clamp(gcol, vec3<f32>(0.5), vec3<f32>(1.6)), hue_k);
        color = mix(color, rock_t, rock_w);
    } else {
        color = mix(color, mix(cz, cx, side_w) * macro_v, steep_col);
    }
    // Far macro variation (painted lane, 2026-12-06): past 70 yd the tiled ground reads as one flat sheet, so two slow
    // noise octaves (about 150 and 45 yd) lay light and dark banks and a slight warm/cool drift over it, fading in
    // with distance so the near ground keeps its painted detail untouched.
    if (wow_light.point_count.z > 0.5) {
        // Steep faces included (2026-12-06, proof combined-build-4): the far hillsides are steep triplanar rock, and
        // leaving them out left exactly the flat grey sheets this was meant to break. Their banks run along the face.
        let far_k = smoothstep(70.0, 240.0, length(wp - view.world_position.xyz));
        let mp = wp.xz + vec2<f32>(wp.y * 1.3, wp.y * 0.7) * steep;
        let m1 = tp_noise(mp / 150.0 + vec2<f32>(17.3, 5.1));
        let m2 = tp_noise(mp / 45.0 + vec2<f32>(3.7, 41.9));
        let bank = (m1 * 0.65 + m2 * 0.35) - 0.5;
        let drift = tp_noise(wp.xz / 210.0 + vec2<f32>(91.0, 13.0)) - 0.5;
        let tint = vec3<f32>(1.0 + 0.10 * drift, 1.0, 1.0 - 0.12 * drift) * (1.0 + mix(0.30, 0.45, steep) * bank);
        color = mix(color, color * tint, far_k);
    }

    // The sheen mask, blended with the colour's splat weights (the fragment program's
    // `secondary · texture[0].w`).
    var specmask = s0.a;
    specmask = mix(specmask, s1.a, a.r);
    specmask = mix(specmask, s2.a, a.g);
    specmask = mix(specmask, s3.a, a.b);
    @if(VERTEX_TANGENTS) for (var k = 0; k < 4; k++) {
        if (ha[k] > 0.0) {
            specmask = mix(specmask, hs[k].a, ha[k]);
        }
    }

    color *= in.tint;
    // `WOW_TERRAIN_PBR=1` (params.w 9): the blended ground handed to Bevy's own lighting, the same `apply_pbr_lighting`
    // our glTF props take, so the sun, shadows, ambient and every Bevy view feature (environment light, SSAO, contact
    // shadows) act on the ground and the props alike. Like the props (`make_unlit`), the albedo goes in as the raw
    // gamma values the frame holds. `=linear` (10) decodes the albedo, lights it and encodes the result instead
    // (comparison). The Classic lighting and wetness below are replaced on this path; fog, haze and grade still run.
    // Default off.
    var pbr_rgb = vec3<f32>(0.0);
    let pbr_path = t.params.w > 8.5;
    // The exposure match to the Classic ground rides in the fraction: w = 9 (or 10, linear) + gain / 10.
    let pbr_lin10 = t.params.w > 9.75;
    let pbr_gain = (t.params.w - select(9.0, 10.0, pbr_lin10)) * 10.0;
    // The linear HDR frame (row 20.y, the default on our map since 2026-12-14): the albedo is decoded and lit in linear
    // light by Bevy's sun, ambient and environment (their colours decoded too, `custom_gltf::sync_model_light`), then
    // encoded once, unclamped, so the fog and haze below run on the same gamma values as before and the exit decode
    // hands the tonemapper linear light above 1 where the ground is that bright. The gain is a gamma-space exposure.
    let pbr_linear = pbr_lin10 || linear_frame_on();
    if (pbr_path) {
        var pin = pbr_input_new();
        var albedo = max(color, vec3<f32>(0.0));
        if (pbr_linear) {
            albedo = select(pow((albedo + vec3<f32>(0.055)) / 1.055, vec3<f32>(2.4)), albedo / 12.92, albedo <= vec3<f32>(0.04045));
        }
        // Rain (row 20.z = 1 + wet): wet ground darkens and smooths, and flat hollows fill to puddles that mirror the sky
        // through the camera's environment map. The same noise field as the Classic puddles, so they sit where they did.
        let p_wet = clamp(wow_light.point_count.z - 1.0, 0.0, 1.0);
        // Puddles on more of the flat ground (ECO4: lantern point lights glint in them at night).
        let p_pud = smoothstep(0.86, 0.96, wn.y) * smoothstep(0.4, 0.75, p_wet)
            * smoothstep(0.38, 0.46, wet_noise(wp.xz / 9.0) * 0.65 + wet_noise(wp.xz / 3.1) * 0.35);
        albedo *= mix(1.0, 0.62, p_wet * 0.85) * mix(1.0, 0.7, p_pud);
        let dry_rough = clamp(0.95 - 0.35 * pbr_gloss, 0.45, 1.0);
        pin.material.base_color = vec4<f32>(albedo, 1.0);
        // Wet ground goes smooth enough for a lantern to leave a glint, a puddle near mirror-smooth (water's F0 is about 2%,
        // so the lift in reflectance is small; the smoothness does the work).
        pin.material.perceptual_roughness = mix(mix(dry_rough, 0.32, p_wet * 0.85), 0.07, p_pud);
        pin.material.metallic = 0.0;
        pin.material.reflectance = vec3<f32>(mix(0.25, 0.5, max(p_wet * 0.6, p_pud)));
        pin.diffuse_occlusion = vec3<f32>(pbr_ao * mix(1.0, rock_ao, rock_w));
        pin.frag_coord = in.clip_position;
        pin.world_position = in.world_position;
        pin.world_normal = wn;
        pin.N = normalize(mix(normalize(mix(pbr_spec_n, rock_n, rock_w)), wn, p_pud));
        pin.V = normalize(view.world_position.xyz - in.world_position.xyz);
        pin.is_orthographic = false;
        pin.flags = mesh[in.instance_index].flags;
        pbr_rgb = max(apply_pbr_lighting(pin).rgb, vec3<f32>(0.0));
        if (pbr_linear) {
            pbr_rgb = select(1.055 * pow(pbr_rgb, vec3<f32>(1.0 / 2.4)) - vec3<f32>(0.055), pbr_rgb * 12.92, pbr_rgb <= vec3<f32>(0.0031308));
        }
        // The gain is an exposure on the light: on the linear frame it scales linear light (its 2.4th root here, before
        // the exit decode), so the ground keeps the gamma frame's balance against the Bevy-lit glTF props.
        // (The Bevy light is 0.7 of the gamma frame's there, custom_gltf `LINEAR_LIGHT`: the ground takes it back.)
        pbr_rgb *= select(pbr_gain, pow(max(pbr_gain / 0.7, 0.0), 1.0 / 2.4), linear_frame_on());
    }
    var primary = in.primary;
    var sun_visibility = 1.0;
    let plus_shadows = wow_light.sh_c16.w > 0.5
        && (mesh[in.instance_index].flags & MESH_FLAGS_SHADOW_RECEIVER_BIT) != 0u;
    if (plus_shadows) {
        let view_z = (view.view_from_world * in.world_position).z;
        for (var i = 0u; i < lights.n_directional_lights; i += 1u) {
            if ((lights.directional_lights[i].flags & DIRECTIONAL_LIGHT_FLAGS_SHADOWS_ENABLED_BIT) != 0u) {
                sun_visibility *= soft_directional_shadow(i, in.world_position, normalize(in.world_normal), view_z);
                // Bevy's built-in contact shadow (`WOW_CONTACT_SHADOWS=1` puts `ContactShadows` on the world camera and
                // flags the sun): a short depth-buffer march toward the sun that grounds what the cascades miss.
                @if(CONTACT_SHADOWS && DEPTH_PREPASS)
                if (sun_visibility > 0.0 && contact_shadows_settings.linear_steps > 0u
                        && (lights.directional_lights[i].flags & DIRECTIONAL_LIGHT_FLAGS_CONTACT_SHADOWS_ENABLED_BIT) != 0u) {
                    sun_visibility *= calculate_contact_shadow(in.world_position.xyz, in.clip_position.xy,
                        lights.directional_lights[i].direction_to_light, contact_shadows_settings.linear_steps);
                }
            }
        }
        // Round 4: rain light is soft and shadowless: cast shadows fade with the wet lever (row 20.z = 1 + wet).
        sun_visibility = mix(sun_visibility, 1.0, clamp(wow_light.point_count.z - 1.0, 0.0, 1.0) * 0.9);
        primary = clamp(in.non_sun + in.sun * sun_visibility, vec3<f32>(0.0), vec3<f32>(1.0));
    }

    // Rebuild before the clamp; point lights and sunlight remain unoccluded.
    @if(SCREEN_SPACE_AMBIENT_OCCLUSION) let ao = textureLoad(screen_space_ambient_occlusion_texture, vec2<i32>(in.clip_position.xy), 0).r;
    @if(SCREEN_SPACE_AMBIENT_OCCLUSION) primary = clamp(in.non_sun + in.sun * sun_visibility - wow_light.light_ambient.rgb * (1.0 - ao),
        vec3<f32>(0.0), vec3<f32>(1.0));

    // Ground PBR relief: the detail normal's sun N.L change scales the whole lit term, so it still shows
    // where the per-vertex sum is already clamped at white (bright daylight). Both factors are 1 elsewhere.
    primary *= pbr_ao * clamp(1.0 + t.tune.x * pbr_relief * sun_visibility, 0.35, 1.5);
    // Rock face relief: the detail normal's change of N.L against the mesh normal, its sky-fill change, and the tile's occlusion.
    if (rock_w > 0.01 || scree_w > 0.01) {
        let l_r = -normalize(wow_light.light_sun.xyz);
        let rk = clamp(rock_w + scree_w * 0.5, 0.0, 1.0);
        let relief = max(dot(rock_n, l_r), 0.0) - max(dot(wn, l_r), 0.0);
        primary *= clamp(1.0 + 1.2 * rk * (relief * sun_visibility + 0.3 * (rock_n.y - wn.y)), 0.45, 1.6) * mix(1.0, rock_ao, rk);
    }
    // Steep faces, painted lane (2026-12-07, proof far-hill-1): a near-vertical face gets almost no sun at noon and only
    // the flat ambient, so with fog off the hillsides drew near black (slope-noon-nofog.png) and with fog on the fog
    // colour filled them into one blue-grey sheet. Sky fill: a steep face is lit at least by the ambient lifted and a
    // quarter of the sun's colour, as bounce and open sky do on a real cliff. Follows the light rows, so night stays dark.
    if (wow_light.point_count.z > 0.5) {
        let sky_fill = wow_light.light_ambient.rgb * 1.3 + wow_light.light_diffuse.rgb * 0.25;
        primary = max(primary, sky_fill * steep);
    }

    // Cast shadows by day: the real-time sun shadow (trees, buildings, props) goes deeper and takes the sky's cool tint,
    // so a canopy reads as a shadow on the forest floor and not a faint darker patch (render lane round 2; PS16 lighting 5.5:
    // "no canopy shadow, too much uniform ambient"). Gated by the sun's strength, so night and overcast keep their light.
    if (wow_light.point_count.z > 0.5) {
        let sdv = wow_light.light_diffuse.rgb;
        let dayk = smoothstep(0.25, 0.55, max(sdv.r, max(sdv.g, sdv.b)));
        primary *= mix(vec3<f32>(1.0), vec3<f32>(0.70, 0.78, 0.94), (1.0 - sun_visibility) * dayk);
        // Round 4: a cast shadow keeps a cool sky fill, about half the lit ground, never black (ChatGPT round 3: "hard, very dark
        // character shadow", shadows 4/10). Only where the sun map says shadow; faces turned from the sun keep their own light.
        let lit_full = clamp(in.non_sun + in.sun, vec3<f32>(0.0), vec3<f32>(1.0));
        let shade_floor = lit_full * vec3<f32>(0.62, 0.70, 0.94); // default (was LAB_LIGHT2 only): a cast shadow at dusk keeps its ground (no near-black bands)
        // LAB_LIGHT2: the floor holds at a low sun too (dayk is near 0 by dusk, which left a cast shadow black).
        let floor_k = smoothstep(0.06, 0.30, max(sdv.r, max(sdv.g, sdv.b)));
        primary = mix(primary, max(primary, shade_floor), (1.0 - sun_visibility) * floor_k);
    }

    // MCSH baked shadow. With `pixelShaders` and `specular` on, terrain is one pass through
    // `terrainp_s.bls`, which reads the MCSH bit from the blend texture's alpha (1 lit, 0 shadowed)
    // and uses it twice, below; with them off the reference draws a separate ambient-tint overlay.
    // Our `shadow_array` is 255 shadowed, 0 lit; a chunk with no MCSH map (`uv_b.y < 0`) is lit.
    var shadow_lit = 1.0;
    let si = in.uv_b.y;
    if (si >= 0.0) {
        let mcsh = textureSample(shadow_array, splat_samp, auv, i32(round(si))).r;
        shadow_lit = 1.0 - mcsh;
    }

    // The `terrainp_s.bls` combine, then an LDR clamp:
    //   diffuse  = tex · primary · (0.3·shadow + 0.7)   (a flat −30% in shadow, no tint)
    //   specular = sheen · mask · shadow                 (none in shadow)
    // Painted dusk (row 20.z lane, 20.w = WOW_RIM switch): a low sun warms the lit term, drops the
    // albedo's saturation 15%, and backlights silhouettes seen toward the sun (additive, <=0.35).
    var dusk_tint = vec3<f32>(1.0);
    var dusk_rim = vec3<f32>(0.0);
    if (wow_light.point_count.z > 0.5 && wow_light.point_count.w > 0.5) {
        let ls = -normalize(wow_light.light_sun.xyz); // to-light
        let sun_low = 1.0 - smoothstep(0.342, 0.707, ls.y); // full below 20 deg, gone by 45
        let sd = wow_light.light_diffuse.rgb;
        let warm = sd / max(max(sd.r, max(sd.g, sd.b)), 1e-3);
        dusk_tint = mix(vec3<f32>(1.0), warm, 0.12 * sun_low * clamp(dot(wn, ls), 0.0, 1.0));
        color = mix(color, vec3<f32>(dot(color, vec3<f32>(0.299, 0.587, 0.114))), 0.05 * sun_low);
        let vdir = normalize(view.world_position.xyz - in.world_position.xyz); // to-eye
        let lh = normalize(vec3<f32>(ls.x, 0.0, ls.z) + vec3<f32>(1e-5, 0.0, 0.0));
        let toward = max(dot(-vdir, lh), 0.0);
        dusk_rim = sd * (0.35 * pow(1.0 - max(dot(wn, vdir), 0.0), 3.0) * toward * sun_low);
    }
    // LAB_LIGHT2: a richer sunlit ground. By day the ground albedo gains saturation and brightness (grass most), so lit
    // ground reaches the references' brightness (they paint it about 3x brighter in linear light than the Classic sum
    // allows) and the sun/shade difference opens; shade keeps its own, darker value. Weighted by the sun's strength.
    if (wow_light.points[511].w > 0.5) {
        let sdv2 = wow_light.light_diffuse.rgb;
        let day2 = smoothstep(0.25, 0.55, max(sdv2.r, max(sdv2.g, sdv2.b)));
        let sunk = clamp(sun_visibility, 0.0, 1.0) * shadow_lit;
        let grass = smoothstep(0.0, 0.06, color.g - max(color.r, color.b));
        let gain = 1.0 + day2 * sunk * (0.05 + 0.04 * grass);
        let lc2 = dot(color, vec3<f32>(0.299, 0.587, 0.114));
        color = mix(vec3<f32>(lc2), color, 1.0 + day2 * (0.05 + 0.04 * grass)) * gain;
    }
    // Rain: darker albedo, then (after lighting) a grazing sky sheen and flat-ground puddles.
    let wet = clamp(wow_light.point_count.z - 1.0, 0.0, 1.0);
    let wet_vdir = normalize(view.world_position.xyz - in.world_position.xyz);
    let wet_fres = pow(1.0 - max(dot(wn, wet_vdir), 0.0), 6.0);
    let wet_flat = smoothstep(0.9, 0.98, wn.y);
    let wet_pud = wet_flat * smoothstep(0.5, 0.8, wet) * smoothstep(0.44, 0.52, wet_noise(wp.xz / 9.0) * 0.65 + wet_noise(wp.xz / 3.1) * 0.35);
    // Wet soil and grass go deeper and richer, not paler: darker and ~10% more saturated.
    color *= 1.0 - 0.18 * wet - 0.12 * wet_pud;
    color = mix(vec3<f32>(dot(color, vec3<f32>(0.299, 0.587, 0.114))), color, 1.0 + 0.10 * wet);
    let diffuse_term = color * primary * dusk_tint * (0.3 * shadow_lit + 0.7) + dusk_rim * shadow_lit;
    var spec_term = in.specular * specmask * shadow_lit;
    if (plus_shadows) {
        spec_term *= sun_visibility;
    }
    // Roughness-driven sun sheen on the detail normal (ground PBR lane only; gloss is 0 elsewhere).
    if (pbr_gloss > 0.0) {
        let pv = normalize(view.world_position.xyz - in.world_position.xyz);
        let ph = normalize(-normalize(wow_light.light_sun.xyz) + pv);
        let expo = mix(6.0, 90.0, clamp(pbr_gloss * 3.0, 0.0, 1.0));
        spec_term += wow_light.light_spec.rgb * (pow(max(dot(pbr_spec_n, ph), 0.0), expo) * pbr_gloss * 0.9 * shadow_lit);
    }
    // The sky colour (fog) mirrored: a faint film on all wet ground at grazing angles, a strong fresnel in puddles.
    let wet_sky = wow_light.fog_color.rgb * 1.05;
    // Dry-ground film: grazing angles only (~40% of before, no near-ground film). Puddles reflect a darker sky.
    let wet_k = wet * 0.12 * wet_fres * (1.0 - wet_pud) + wet_pud * (0.25 + 0.4 * wet_fres);
    let wet_mir = mix(wet_sky, wet_sky * 0.55, wet_pud);
    var tuned = mix(diffuse_term + spec_term, wet_mir, clamp(wet_k, 0.0, 0.9) * (0.4 + 0.6 * shadow_lit));
    // Puddle ripples: one expanding ring per ~0.6 m cell, staggered by cell hash, only inside puddles.
    let rc = wp.xz * 1.6;
    let rcell = floor(rc);
    let rph = fract(globals.time * 0.7 + wet_hash(rcell));
    let rctr = vec2<f32>(0.25) + 0.5 * vec2<f32>(wet_hash(rcell + vec2<f32>(7.0, 3.0)), wet_hash(rcell + vec2<f32>(1.0, 9.0)));
    let ring = smoothstep(0.07, 0.0, abs(length(fract(rc) - rctr) - rph * 0.28)) * (1.0 - rph);
    tuned += wet_sky * ((wet_pud * 0.6 + wet * wet_flat * 0.22) * ring);
    // Puddle glints: small bright flecks of sky, and a mid-tone lift on wet ground so it never just goes dark.
    tuned += wet_sky * (wet_pud * 0.45 * smoothstep(0.72, 0.9, wet_noise(wp.xz * 5.0)));
    // Lantern glints: the shared point-light table (row 20+), specular on wet ground; wide streaks in puddles.
    var lant = vec3<f32>(0.0);
    let lcount = min(u32(wow_light.point_count.x), 24u);
    for (var li2 = 0u; li2 < lcount; li2++) {
        let lp = wow_light.points[2u * li2];
        let ldv = lp.xyz - wp;
        let ld = length(ldv);
        if (ld < lp.w) {
            let lh = normalize(normalize(ldv) + wet_vdir);
            let lsp = pow(max(dot(wn, lh), 0.0), mix(64.0, 14.0, wet_pud));
            let latt = 1.0 - ld / lp.w;
            lant += wow_light.points[2u * li2 + 1u].rgb * (lsp * latt * latt);
        }
    }
    tuned += lant * (wet * (0.25 + 0.75 * wet_pud) * 1.2);
    tuned = clamp(tuned, vec3<f32>(0.0), vec3<f32>(1.0));
    // The linear HDR frame keeps light above 1 (the tonemapper and bloom take it); the gamma frame clamps as the reference.
    let hi = select(1.0, 64.0, linear_frame_on());
    if (pbr_path) {
        tuned = clamp(pbr_rgb, vec3<f32>(0.0), vec3<f32>(hi));
    }

    // Gamma-space GL_LINEAR fog on planar eye-Z, as the reference computes `fogcoord`, not radial
    // distance. Per pixel matches its per-vertex fog, since a linear factor interpolates exactly.
    var dbg_fog = 1.0;
    if (wow_light.fog_color.w > 0.5) {
        let eye_z = -(view.view_from_world * vec4<f32>(in.world_position.xyz, 1.0)).z;
        let denom = max(wow_light.fog_params.y - wow_light.fog_params.x, 0.001);
        var factor = clamp((wow_light.fog_params.y - eye_z) / denom, 0.0, 1.0);
        // Plus only: gentle radial atmospheric perspective with bounded height density and
        // smooth horizon convergence to 0.0 at fog_end so detailed terrain blends into WDL.
        if (wow_light.fog_params.z > 0.5) {
            let ray = in.world_position.xyz - view.world_position.xyz;
            let distance = length(ray);
            let midpoint_y = 0.5 * (in.world_position.xyz.y + view.world_position.y);
            let density = exp(clamp(-wow_light.wmo_fog_params.w * (midpoint_y - wow_light.wmo_fog_params.z), -0.45, 0.45));
            let t = clamp((distance - wow_light.fog_params.x) / denom, 0.0, 1.0);
            let horizon_fade = 1.0 - smoothstep(0.70, 1.0, t);
            factor = clamp(exp(-t * 1.65 * density) * horizon_fade, 0.0, 1.0);
        }
        factor *= classic_haze(in.world_position.xyz);
        // Render lane round 3: thin the haze in the 150 to 400 yd band (a third of what it takes returns), easing out to 900 yd,
        // so far hills keep grass, rock and forest colour; each further ridge is still hazier, so the layers still step bluer.
        if (wow_light.point_count.z > 0.5) {
            let hd3 = length(in.world_position.xyz - view.world_position.xyz);
            let band = smoothstep(120.0, 200.0, hd3) * (1.0 - smoothstep(400.0, 900.0, hd3));
            factor = factor + (1.0 - factor) * 0.34 * band;
        }
        dbg_fog = factor;
        // Mid-distance haze tint (painted maps, 2026-12-07, lab pv11-slope-noon): the blue fog colour washed hills at 150 to
        // 400 yd to one blue-grey. Up to about 300 yd the haze is a warmer, paler green-grey at the fog's own brightness, so
        // hills keep their hue; past about 650 yd it is the fog colour again (the far mountains keep their aerial blue).
        var haze_col = wow_light.fog_color.xyz;
        if (wow_light.point_count.z > 0.5) {
            let hd = length(in.world_position.xyz - view.world_position.xyz);
            let fl = dot(haze_col, vec3<f32>(0.30, 0.55, 0.15));
            // 2026-12-11 (render lane): the yellow-olive tint (1.04, 1.07, 0.86 at 0.7) put one brown wash over everything inside
            // 300 yd at dusk, so the village, hills and castle read one layer. Cool blue-grey now (ChatGPT PS16: foreground cool, mid-distance blue-grey, far horizon warm), and the far end of this ramp
            // (300 to 650 yd) is the fog colour, which the lab pulls to the sky's own horizon colour: layers separate by tint.
            let warm = mix(haze_col, vec3<f32>(fl) * vec3<f32>(0.90, 1.0, 1.10), 0.55);
            // Aerial perspective (render lane round 2; PS16: "distant ridges flat and exposed, not blue"): at dusk the fog colour
            // is orange, and every far layer took it. Far layers lean to a luminance-matched blue-violet grey by how warm the fog
            // is (a blue fog is untouched), more with distance, so ridges recede in cool layers against the warm sky.
            let warmth = clamp((haze_col.r - haze_col.b) * 2.2, 0.0, 1.0);
            let cool = vec3<f32>(fl) * vec3<f32>(0.86, 0.95, 1.22);
            let far_col = mix(haze_col, cool, 0.55 * warmth);
            haze_col = mix(warm, far_col, smoothstep(300.0, 650.0, hd));
            haze_col = mix(haze_col, mix(haze_col, cool, 0.5 * warmth), smoothstep(150.0, 300.0, hd) * (1.0 - smoothstep(300.0, 650.0, hd)));
        }
        // Far ground keeps its material differences through the haze (terrain-paint lane, 2026-12-12). WOW_TERRAIN_DEBUG=fog
        // showed only 25 to 40 % of the ground colour left on the hills at 200 to 450 yd, so rock, scree and grass all came
        // out one blue-grey sheet while the slope blend under it was right (WOW_TERRAIN_DEBUG=slope). The haze still sets
        // each pixel's brightness and the overall tint, so the hills keep their distance. The ground's own hue (its colour
        // minus its luma: green grass, grey rock, warm scree) is kept at up to 45 % more of its strength than the haze
        // leaves, and the luma difference at up to 20 % more. Lab maps only (row 20 flag); near ground (under 120 yd)
        // is unchanged.
        var keep_hue = vec3<f32>(0.0);
        var keep_luma = 0.0;
        if (wow_light.point_count.z > 0.5) {
            let ramp = smoothstep(120.0, 260.0, length(in.world_position.xyz - view.world_position.xyz));
            let sl = dot(tuned, vec3<f32>(0.299, 0.587, 0.114));
            let extra = (1.0 - factor) * ramp;
            keep_hue = (tuned - vec3<f32>(sl)) * (0.45 * extra);
            keep_luma = (sl - 0.30) * (0.20 * extra);
        }
        tuned = clamp(mix(haze_col, tuned, factor) + keep_hue + vec3<f32>(keep_luma), vec3<f32>(0.0), vec3<f32>(hi));
        // Far banks over the haze (painted maps, 2026-12-06, proof combined-build-5): past about 150 yd the haze takes most
        // of the ground colour, so the variation under it never showed and far hillsides read as flat blue-grey sheets.
        // The same slow noise, as light and shade on the hazed colour, strongest where the haze is.
        if (wow_light.point_count.z > 0.5) {
            let hw = in.world_position.xyz;
            let hp = hw.xz + vec2<f32>(hw.y * 1.3, hw.y * 0.7);
            let hb = tp_noise(hp / 150.0 + vec2<f32>(17.3, 5.1)) * 0.6 + tp_noise(hp / 45.0 + vec2<f32>(3.7, 41.9)) * 0.4 - 0.5;
            let hk = smoothstep(70.0, 240.0, length(hw - view.world_position.xyz)) * (1.0 - factor * 0.5);
            tuned = tuned * (1.0 + 0.34 * hb * hk);
        }
    }

    // Debug views (`WOW_TERRAIN_DEBUG`, params.w). slope (1): the slope blend unfogged, red = cliff rock weight,
    // green = scree weight, blue = the steep side-projection weight; distance bands every 100 yd darken slightly.
    // fog (2): how much of the ground colour survives the fog and haze (white = all, black = none).
    // layers (3): layers 4 to 7 of an 8-layer chunk, red / green / blue / yellow by their alpha over the grey ground.
    let dbg = t.params.w;
    if (dbg > 0.5 && dbg < 1.5) {
        let band = 0.85 + 0.15 * step(0.5, fract(length(wp - view.world_position.xyz) / 200.0));
        tuned = vec3<f32>(rock_w, scree_w * 2.0, steep_col) * band;
    } else if (dbg > 1.5 && dbg < 2.5) {
        tuned = vec3<f32>(dbg_fog);
    } else if (dbg > 2.5 && dbg < 3.5) {
        var dc = vec3<f32>(dot(tuned, vec3<f32>(0.3, 0.55, 0.15))) * 0.6;
        @if(VERTEX_TANGENTS) dc = mix(dc, vec3<f32>(1.0, 0.1, 0.1), ha.x);
        @if(VERTEX_TANGENTS) dc = mix(dc, vec3<f32>(0.1, 1.0, 0.1), ha.y);
        @if(VERTEX_TANGENTS) dc = mix(dc, vec3<f32>(0.15, 0.3, 1.0), ha.z);
        @if(VERTEX_TANGENTS) dc = mix(dc, vec3<f32>(1.0, 0.9, 0.1), ha.w);
        tuned = dc;
    }

    // Raw gamma out: the framebuffer holds gamma bytes and blends in gamma like the reference's;
    // the frame's one decode is the FFXGlow combine.
    return vec4<f32>(frame_rgb(tuned), 1.0);
}
