// Liquid shader, one arm per reference liquid renderer:
//   ADT MCLQ river/ocean (`0x6851b0`/`0x685010`): `ocean0_s.bls`, the depth swatch on stage 0 and
//     the animated sheet on stage 1; the only arm with a depth ramp.
//   WMO MLIQ water (`0x6b62e0` category 0), split on `MOGP.flags & 0x48`: exterior `0x6b6630`
//     binds `MapObjExtWater0.bls`, interior `0x6b6420` is fixed-function and unlit.
//   Magma/slime (`0x6b68f0` WMO, `0x68dca0` ADT): the sheet is the opaque body.
//
// The ADT combine, `Shaders\Pixel\ocean0_s.bls` (0.25 is the program's own `PARAM`):
//   rgb   = primary·colorTex.rgb + detail.rgb + (secondary + 0.25)·detail.a
//   alpha = colorTex.a
// colorTex is the depth swatch off the zone's `Light.dbc` water bands (IntBand 16/17 river/lake,
// 14/15 ocean), rebuilt every frame (`0x680b90`, refill `0x58acd0`); detail is the `lake_a` or
// `ocean_h` frame, near-black RGB and the ripple in alpha, which its authored mips fade with
// distance, so the sampler's mips and anisotropy matter; primary is the lit default white vertex
// (`glColorMaterial`); secondary is the sun sheen.
// The ADT water alpha is the swatch's own: the `0xc7fbc0` LUT texture binds only behind
// `[0xc800ec]` (`0x685244`-`0x685257`), which never holds one (its one store, `0x68c7f8`, is 0).
// Deviation: this is the `specular`/`pixelShaders` = 1 leg the reference install runs; both CVars
// (`0x6886a0`/`0x688712`) default to 0, where water has no program, no specular, a plain ADD
// combine and no blend. An active ARB program bypasses the texture environment.
//
// Culling is off for every kind: all four reference liquid passes disable GL_CULL_FACE. Water
// blends with depth write off; magma and slime are opaque and write depth. Output is raw gamma.

import bevy_pbr::render::mesh_functions;
import bevy_pbr::render::pbr_types::pbr_input_new;
import bevy_pbr::render::pbr_functions::apply_pbr_lighting;
import bevy_pbr::render::mesh_types::MESH_FLAGS_SHADOW_RECEIVER_BIT;
import bevy_pbr::render::forward_io::Vertex;
import bevy_pbr::render::view_transformations::position_world_to_clip;
import bevy_pbr::render::view_transformations::depth_ndc_to_view_z;
@if(DEPTH_PREPASS) import bevy_pbr::render::mesh_view_bindings::depth_prepass_texture;
import bevy_pbr::render::mesh_view_bindings::view;
import bevy_pbr::render::mesh_view_bindings::globals;
import bevy_pbr::render::mesh_view_bindings::view_transmission_texture;
import bevy_pbr::render::mesh_view_bindings::view_transmission_sampler;

@group(constants::MATERIAL_BIND_GROUP) @binding(100) var frames: texture_2d_array<f32>;
@group(constants::MATERIAL_BIND_GROUP) @binding(101) var frames_samp: sampler;

struct LiquidParams {
    // x = fullbright (magma/slime); y = ocean swatch; z = interior fog; w = sun-sheen shininess.
    kind: vec4<f32>,
    // x = renderer (`LiquidPath`): 0 = ADT MCLQ, 1 = WMO exterior, 2 = WMO interior; y = stylized
    // arm (own packs' water); z = its depth bytes per yard; w reserved.
    path: vec4<f32>,
    // y = frame count; z = scroll flag (WMO magma/slime only, liquid nibbles 6/7); w = clock
    // enable (0 on a deterministic run).
    anim: vec4<f32>,
    // The painted lake's sky: 0..4 the Light.dbc SkyColor stops (zenith first), 5.xyz the visible
    // sun, camera to sun (`surface::sync_painted_sky`); zero until synced.
    sky: array<vec4<f32>, 6>,
};
@group(constants::MATERIAL_BIND_GROUP) @binding(102) var<uniform> w: LiquidParams;

// The prefix of the shared global light (`lighting::global_light`); it must match row for row.
struct WowLight {
    light_ambient: vec4<f32>,      // 0  rgb = ambient; w = Mod2x scale
    light_diffuse: vec4<f32>,      // 1  rgb = sun diffuse; w = clamp flag
    light_sun: vec4<f32>,          // 2  xyz = sun travel direction (to-light = −xyz)
    light_spec: vec4<f32>,         // 3  rgb = row-9 specular colour; w = terrain shininess, unread
    fog_color: vec4<f32>,          // 4  rgb = scene fog (block 1, gamma 0..1); w = enable (>0.5)
    fog_params: vec4<f32>,         // 5  x = start yd; y = end yd; w = the farclip wall
    _sh: array<vec4<f32>, 6>,      // 6-11  model SH coefficients, unread here
    _sh_c16: vec4<f32>,            // 12
    water_river: array<vec4<f32>, 2>, // 13-14 river/lake shallow, deep (IntBand 16/17); w = alpha
    water_ocean: array<vec4<f32>, 2>, // 15-16 ocean shallow, deep (IntBand 14/15); w = alpha
    _grade: vec4<f32>,             // 17
    wmo_fog_color: vec4<f32>,      // 18 rgb = interior fog (block 2); w = enable
    wmo_fog_params: vec4<f32>,     // 19 x = start yd; y = end yd
    point_count: vec4<f32>,        // 20 x = live point lights; y = the linear-HDR lane
    // Two rows per light (`global_light::build_light_data`): `[pos.xyz, range]`, `[rgb, 0]`.
    points: array<vec4<f32>, 512>,
};
@group(constants::MATERIAL_BIND_GROUP) @binding(90) var<storage, read> wow_light: WowLight;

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

struct LiquidVsOut {
    @builtin(position) clip_position: vec4<f32>,
    @location(0) world_position: vec4<f32>,
    @location(1) world_normal: vec3<f32>,
    @location(2) uv: vec2<f32>,
    @location(3) depth: f32,
    // The sun sheen, per vertex and interpolated, as the reference's fixed-function stage does.
    @location(4) secondary_vtx: vec3<f32>,
    // A WMO interior pool's `MOMT.diffColor`, as its reference vertex carries; white elsewhere.
    @location(5) vcolor: vec4<f32>,
    // `MeshTag` bit 30: the room's per-frame interior-fog gate, the reference's `[0xca7f00]`.
    @location(6) @interpolate(flat) room_fog: u32,
}

// Sun sheen (`secondary`): the Blinn highlight `light_spec.rgb · (N·H)^shininess`.
fn sun_sheen(world_normal: vec3<f32>, world_pos: vec3<f32>) -> vec3<f32> {
    let n = normalize(world_normal);
    let to_light = -normalize(wow_light.light_sun.xyz);
    // Local viewer, per vertex: the reference sets `GL_LIGHT_MODEL_LOCAL_VIEWER = 1` at `0x59cf89`.
    let to_view = normalize(view.world_position.xyz - world_pos);
    let half_v = normalize(to_light + to_view);
    let ndoth = max(dot(n, half_v), 0.0);
    // No `N·L > 0` specular gate: the sun stays between +20° and +37° (`DayNight::SetDirection`),
    // so N·L on the flat up normal is always > 0. Shininess is water's own (6.0, `[0x8102e8]`) and
    // material specular is white (`SetRenderState(3, 0xffffffff)`). The reference's specular light
    // colour (`CGLight+0x48` to `glLightfv(GL_SPECULAR)`) is not pinned; row 9 stands in for it.
    return wow_light.light_spec.rgb * pow(ndoth, max(w.kind.w, 1.0));
}

fn anim_time() -> f32 {
    return w.anim.w * globals.time;
}

// The 24 fps flip, 30 frames over 1.25 s (`0x68aac0`), floored to a whole frame.
fn frame_layer() -> i32 {
    return i32(floor(anim_time() * 24.0) % max(w.anim.y, 1.0));
}

fn apply_scroll(uv: vec2<f32>) -> vec2<f32> {
    // Magma/slime scroll (liquid nibbles 6/7): the reference's stage-0 texture matrix (`0x6b68f0`,
    // pushed at `0x6b6ae3`) translates v by `fmod(t, 10) · 0.1` (rate `[0x801620]`, period
    // `[0x80e5a0]`), continuously; its phase is machine uptime, so only rate and period match.
    // REPEAT wrapping hides the reset.
    return vec2<f32>(uv.x, uv.y + w.anim.z * fract(anim_time() / 10.0));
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

// Planar eye-Z GL_LINEAR fog in gamma space, as terrain.wgsl; GL_FOG defaults on (`0x593bf0`) and
// no liquid pass turns it off. Block 1 (`+0x70/74/78`) is the scene fog (`0x66ff20`); block 2
// (`+0x80/84/88`) is the interior haze, eased toward the MFOG or zone target over about 4 s
// (`0x6cf054`). Only the WMO geometry pass (`0x6b51d9`/`0x6b51ea`) and the WMO liquid pass
// (`0x6b6323` to `0x6b6342`) submit block 2, under the room gate `[0xca7f00]`: `w.kind.z` is its
// static half (`MOGI & 0x48`), `room_fog` the per-frame half.
fn apply_fog(rgb: vec3<f32>, world_pos: vec3<f32>, room_fog: u32) -> vec3<f32> {
    var fog_color = wow_light.fog_color;
    var fog_span = wow_light.fog_params.xy;
    if (w.kind.z > 0.5 && room_fog != 0u) {
        fog_color = wow_light.wmo_fog_color;
        fog_span = wow_light.wmo_fog_params.xy;
    }
    if (fog_color.w <= 0.5) {
        return rgb;
    }
    let eye_z = -(view.view_from_world * vec4<f32>(world_pos, 1.0)).z;
    let denom = max(fog_span.y - fog_span.x, 0.001);
    var factor = clamp((fog_span.y - eye_z) / denom, 0.0, 1.0);
    // Plus only: gentle radial atmospheric perspective with bounded height density and
    // smooth horizon convergence to 0.0 at fog_end.
    if (wow_light.fog_params.z > 0.5) {
        let ray = world_pos - view.world_position.xyz;
        let distance = length(ray);
        let midpoint_y = 0.5 * (world_pos.y + view.world_position.y);
        let density = exp(clamp(-wow_light.wmo_fog_params.w * (midpoint_y - wow_light.wmo_fog_params.z), -0.45, 0.45));
        let t = clamp((distance - fog_span.x) / denom, 0.0, 1.0);
        let horizon_fade = 1.0 - smoothstep(0.70, 1.0, t);
        factor = clamp(exp(-t * 1.65 * density) * horizon_fade, 0.0, 1.0);
    }
    factor *= classic_haze(world_pos);
    return mix(fog_color.xyz, rgb, factor);
}

@vertex
fn vertex(in: Vertex) -> LiquidVsOut {
    var out: LiquidVsOut;
    let world_from_local = mesh_functions::get_world_from_local(in.instance_index);
    out.world_position =
        mesh_functions::mesh_position_local_to_world(world_from_local, vec4<f32>(in.position, 1.0));
    // water-pass-2 (2026-12-06): the stylized lake and sea surface really moves. Two long wave trains lift the
    // vertices (ADT water cells are about 4 yd, so only the 17 and 9.5 yd trains fit), opening with depth like the
    // shaded swell, so the waterline stays put. The sign matches `swell_slope` as the fragment uses it.
    if (w.path.y > 0.5 && w.path.x < 0.5 && w.kind.x < 0.5 && !(w.path.w > 0.5 && w.path.w < 1.5)) {
        let open_v = smoothstep(1.0, 4.0, in.uv_b.x * 255.0 / max(w.path.z, 1.0)) * select(0.8, 1.0, w.kind.y > 0.5);
        let tv = anim_time();
        let pv = out.world_position.xz;
        let lift = 0.12 * sin(dot(vec2<f32>(0.94, 0.34), pv) * 0.37 + tv * 0.95)
            + 0.07 * sin(dot(vec2<f32>(-0.42, 0.91), pv) * 0.66 + tv * 1.30 + 1.7);
        out.world_position.y -= lift * open_v;
    }
    out.clip_position = position_world_to_clip(out.world_position.xyz);
    out.world_normal = mesh_functions::mesh_normal_local_to_world(in.normal, in.instance_index);
    out.uv = in.uv;
    @if(VERTEX_COLORS) out.vcolor = in.color;
    @if(!VERTEX_COLORS) out.vcolor = vec4<f32>(1.0);
    // Depth coordinate V (0..1) in UV1.x: the swatch row on ADT water, the alpha ramp on WMO.
    out.depth = in.uv_b.x;
    out.secondary_vtx = sun_sheen(out.world_normal, out.world_position.xyz);
    // ADT surfaces carry no `MeshTag`, so they take the scene fog.
    out.room_fog = mesh_functions::get_tag(in.instance_index) & 0x40000000u;
    return out;
}

// ── The ADT depth swatch ─────────────────────────────────────────────────────────────────────
//
// `0x68a830` fills an 8×64 texture, each row the same across its 8 columns, with an exact
// byte-space integer accumulator, `row(i) = c0 + floor(i * (c1 - c0) / 64)` for i = 0..63, so
// row 63 stops short of the deep endpoint. On the ocean (selector 0) the last row's HSV value is
// scaled by 0.9 (`0x68aa13`, `[0x8102ec]`), which `floor(0.9 * byte)` reproduces within 1/255,
// and its alpha is forced to 255 (`0x7bbec0`/`0x7bbec8`). Sampling is LINEAR, no mip, clamped
// (flags `0x201`), so V maps to texel `V*64 - 0.5` and the ocean darkening ramps over the last
// 1/64 of V. The WMO arms use the 256-entry ramp `0xca7f10` instead, which a plain lerp
// reproduces.
fn swatch_row(shallow: vec4<f32>, deep: vec4<f32>, i: f32, ocean: bool) -> vec4<f32> {
    // RGB endpoints are bytes already (`0x68a8fb`/`0x68a902`), so they round back exactly; alpha
    // endpoints are `LightParams` floats the reference quantizes with `floor(v*255)`.
    let c0 = vec4<f32>(round(shallow.rgb * 255.0), floor(shallow.w * 255.0));
    let c1 = vec4<f32>(round(deep.rgb * 255.0), floor(deep.w * 255.0));
    let row = c0 + floor(i * (c1 - c0) / 64.0);
    if ocean && i >= 63.0 {
        return vec4<f32>(floor(row.rgb * 0.9), 255.0) / 255.0;
    }
    return row / 255.0;
}

/// The swatch sampled at depth coord `v`, LINEAR across the two rows it falls between.
fn swatch_at(shallow: vec4<f32>, deep: vec4<f32>, v: f32, ocean: bool) -> vec4<f32> {
    let t = clamp(v * 64.0 - 0.5, 0.0, 63.0);
    let i0 = floor(t);
    return mix(
        swatch_row(shallow, deep, i0, ocean),
        swatch_row(shallow, deep, min(i0 + 1.0, 63.0), ocean),
        t - i0,
    );
}

// ── Stylized water (our own packs: `path.y` = 1) ─────────────────────────────────────────────
//
// Not a reference arm: the lab zone's water, in the spirit of modern WoW water. The frame array
// holds a tileable animated normal map instead of the ripple sheet (RG = tangent normal xy, 0.5 =
// flat; B = foam noise; `tools/gen_world.py` writes it). Inputs: V in `in.depth` is the depth byte
// / 255 (LiquidType word 41 = 1), so yards of water over the vertex = V * 255 / path.z.
//   colour   shallow turquoise to deep blue by depth, lit by the zone light
//   shore    opacity ramps to 0 at the waterline (no hard cut on the sand), foam rides the shallows
//   ripples  two scrolling normal layers at different scales and directions
//   fresnel  sky reflection (fog colour at the horizon, bluer overhead) weighted by view angle
//   glint    sun specular off the rippled normal
fn nmap(uv: vec2<f32>, rate: f32, layer_off: f32) -> vec3<f32> {
    let n = max(w.anim.y, 1.0);
    let f = anim_time() * rate;
    let base = floor(f);
    let a = i32((base + layer_off) % n);
    let b = i32((base + layer_off + 1.0) % n);
    let s0 = textureSampleBias(frames, frames_samp, uv, a, view.mip_bias).rgb;
    let s1 = textureSampleBias(frames, frames_samp, uv, b, view.mip_bias).rgb;
    return mix(s0, s1, f - base);
}

const FLOW_CYCLE: f32 = 2.4;
// UV units per second a flowing surface scrolls at (UV = 0.0585 per yard, so about 2 yd/s).
const FLOW_SPEED: f32 = 0.12;

// A normal-map layer scrolled along the flow, two half-cycle-offset phases cross-faded so the
// scroll stays sharp however long it runs; still water keeps its own slow drift.
fn flow_nmap(uv: vec2<f32>, scale: f32, drift: vec2<f32>, fl: vec2<f32>, fs: f32, wa: f32, ph0: f32, rate: f32, off: f32) -> vec3<f32> {
    let base = uv * scale + drift * anim_time() * (1.0 - fs);
    let ph1 = fract(ph0 + 0.5);
    let a = nmap(base - fl * (FLOW_SPEED * FLOW_CYCLE * scale) * ph0, rate, off);
    let b = nmap(base - fl * (FLOW_SPEED * FLOW_CYCLE * scale) * ph1, rate, off);
    return mix(b, a, wa);
}

// Rolling swell: four directional sine trains (wavelengths about 17, 9.5, 5.2, 3.4 yd) summed as a slope
// field in world XZ. The caller scales it by how open the water is.
fn swell_slope(p: vec2<f32>, t: f32) -> vec2<f32> {
    var s = vec2<f32>(0.0);
    s += vec2<f32>(0.80, 0.60) * (0.34 * cos(dot(vec2<f32>(0.80, 0.60), p) * 0.14 + t * 0.55 + 0.9));
    s += vec2<f32>(-0.20, 0.98) * (0.30 * cos(dot(vec2<f32>(-0.20, 0.98), p) * 0.22 + t * 0.72 + 2.3));
    s += vec2<f32>(0.94, 0.34) * (0.42 * cos(dot(vec2<f32>(0.94, 0.34), p) * 0.37 + t * 0.95));
    s += vec2<f32>(-0.42, 0.91) * (0.36 * cos(dot(vec2<f32>(-0.42, 0.91), p) * 0.66 + t * 1.30 + 1.7));
    s += vec2<f32>(0.71, -0.70) * (0.30 * cos(dot(vec2<f32>(0.71, -0.70), p) * 1.21 + t * 1.75 + 3.1));
    s += vec2<f32>(-0.97, -0.25) * (0.16 * cos(dot(vec2<f32>(-0.97, -0.25), p) * 1.85 + t * 2.20 + 0.6));
    return s;
}

fn hash21(p: vec2<f32>) -> f32 {
    return fract(sin(dot(p, vec2<f32>(127.1, 311.7))) * 43758.5453);
}

// Raindrop rings on a jittered grid, one drop per cell per cycle: xy = slope, z = ring strength.
// Each ring stays inside its own cell (centre jitter 0.2 + radius 0.28 < 0.5), so one hash set per
// layer is the whole cost.
fn rain_rings(p: vec2<f32>, t: f32, rain: f32, cell: f32, seed: f32) -> vec3<f32> {
    let q = p / cell;
    let id = floor(q);
    let f = fract(q) - 0.5;
    let ct = t * 0.85 + hash21(id + seed) * 7.0;
    let cyc = floor(ct);
    let age = fract(ct);
    let key = id + vec2<f32>(cyc * 13.7, cyc * 5.3) + seed;
    let on = step(hash21(key + 9.1), clamp(rain, 0.0, 1.0) * 0.85);
    let c = vec2<f32>(hash21(key), hash21(key + 4.4)) * 0.4 - 0.2;
    let d = length(f - c);
    let x = (d - age * 0.28) / 0.035;
    let ring = exp(-x * x) * (1.0 - age) * (1.0 - age) * on;
    return vec3<f32>((f - c) / max(d, 1e-4) * ring * 0.9, ring);
}

fn stylized_water(in: LiquidVsOut) -> vec4<f32> {
    // `path.w` = the painted lake look (`painted_lake`, default on; WOW_WATER_PAINTED=0 restores this arm).
    if (w.path.w > 0.5 && w.path.w < 1.5) {
        return painted_lake(in);
    }
    let t = anim_time();
    let world_pos = in.world_position.xyz;

    // Yards of water: the 0.12 yd lift hides the vertex-interpolation error at the waterline.
    let d = max(in.depth * 255.0 / max(w.path.z, 1.0) - 0.12, 0.0);

    // Rippled normal: broad slow swell plus finer chop, scrolling apart.
    // Flow: the mesh carries the downhill direction in vertex colour (rg, a = 0; `flow_colors`), zero
    // on level water. Two phases offset by half a cycle cross-fade so the scroll never smears.
    let fl = select(vec2<f32>(0.0), in.vcolor.xy, in.vcolor.w < 0.5);
    let fs = min(length(fl), 1.0);
    let ph0 = fract(t / FLOW_CYCLE);
    let wa = 1.0 - abs(1.0 - 2.0 * ph0);
    let m1 = flow_nmap(in.uv, 0.42, vec2<f32>(0.011, 0.005), fl, fs, wa, ph0, 4.0, 0.0);
    let m2 = flow_nmap(in.uv, 1.7, vec2<f32>(-0.019, 0.012), fl, fs, wa, ph0, 6.0, 11.0);
    // Open water rolls: depth in yards past the shallows opens the swell; a lake keeps about half of
    // the ocean's, and distance flattens it (anti-aliasing) without losing the crests' glitter.
    // water-pass-1 (2026-12-06, not yet seen in a frame): lakes were 0.5 of the ocean's swell opening over 1.8 to 6.5 yd of depth
    // and read as a flat mirror against the WoW Forever references; now 0.8, opening over 1.0 to 4.0 yd.
    let open_k = smoothstep(1.0, 4.0, in.depth * 255.0 / max(w.path.z, 1.0)) * select(0.8, 1.0, w.kind.y > 0.5);
    let gdist = distance(view.world_position.xyz, world_pos);
    let roll = open_k * (1.0 - 0.45 * smoothstep(90.0, 480.0, gdist));
    let swell = swell_slope(world_pos.xz, t) * roll;
    // A lake is calmer than the sea: less chop, so the shore mirror stays clean (WoW Forever refs).
    let lake_calm = select(vec2<f32>(0.7, 0.6), vec2<f32>(1.0), w.kind.y > 0.5);
    let s_big = (m1.xy - 0.5) * 0.9 * lake_calm.x + swell;
    let s_fine = (m2.xy - 0.5) * 1.1 * lake_calm.y;
    // Rain: rings on the surface, driven by `anim.x` (the weather state's rain density).
    var rain_ring = 0.0;
    var rain_slope = vec2<f32>(0.0);
    if (w.anim.x > 0.001) {
        let cam_d = distance(view.world_position.xyz, world_pos);
        let near = 1.0 - smoothstep(35.0, 110.0, cam_d);
        let r1 = rain_rings(world_pos.xz, t, w.anim.x, 2.3, 0.0);
        let r2 = rain_rings(world_pos.xz + vec2<f32>(7.1, 3.3), t * 1.15, w.anim.x, 1.4, 5.0);
        rain_slope = (r1.xy + r2.xy) * near;
        rain_ring = (r1.z + r2.z) * near;
    }
    // Sky reflection reads the swell with a little chop (smooth bands); the glint the full ripple.
    let slope_sky = s_big * 1.7 + s_fine * 0.45 + rain_slope * 0.8;
    let n_sky = normalize(vec3<f32>(slope_sky.x, 1.0, slope_sky.y));
    let slope = s_big + s_fine;

    let v = normalize(view.world_position.xyz - world_pos);
    let ndv = clamp(dot(n_sky, v), 0.0, 1.0);
    let to_light = -normalize(wow_light.light_sun.xyz);

    // Body colour by depth, lit.
    let k = 1.0 - exp(-d / 1.3);
    let shallow_c = vec3<f32>(0.30, 0.62, 0.50);
    // Deep water is a dark teal-grey (the painting's lake), not navy: navy under a lilac sky read purple.
    // v2 (default; path.w 3 = the old look for A/B): cooler teal mirror, as the WoW Forever references and the judge's "cooler, less orange water".
    // path.w 4 = the reflective lake (default; WOW_WATER_REFL=0 restores the look above exactly): v2 colours plus a
    // sky mirror off the dome's own gradient and a scene mirror off the transmission copy, composited in-shader.
    let refl_on = w.path.w > 3.5;
    let v2 = w.path.w < 2.5 || refl_on;
    var deep_c = select(vec3<f32>(0.025, 0.125, 0.15), vec3<f32>(0.03, 0.17, 0.19), v2);
    if (refl_on) {
        deep_c = vec3<f32>(0.02, 0.21, 0.25); // teal shallows into a deeper blue body
    }
    let lit = clamp(
        wow_light.light_ambient.rgb + wow_light.light_diffuse.rgb * 0.55,
        vec3<f32>(0.1),
        vec3<f32>(1.0),
    );
    // water-pass-3 (2026-12-07, docs/proof-1207/build-26): two long swell trains, stronger relief in the sky mirror, a lower
    // mirror share (0.40 cap, was 0.60) so the teal body shows at noon, and a wider glitter band.
    // Ripple modelling: slopes facing the sun brighten, those facing away darken, so the surface
    // reads as moving water even where it reflects a flat sky.
    let wave_shade = clamp(1.0 + 1.0 * dot(s_fine, to_light.xz) + (0.6 + 1.8 * open_k) * dot(s_big, to_light.xz), 0.50, 1.55);
    var body = mix(shallow_c, deep_c, k) * lit * wave_shade;
    // LAB_LIGHT2: a depth colour gradient. Clear turquoise shallows deepen over several yards to a deep blue-teal (the lake read
    // as one flat teal sheet), and the mirror's gold keeps its place in the middle of the lake, not at the bank.
    let l2w = wow_light.points[511].w > 0.5;
    if (l2w && refl_on) {
        let k_deep = 1.0 - exp(-d / 6.0);
        body = mix(body, vec3<f32>(0.012, 0.095, 0.15) * lit * wave_shade, k_deep * 0.62);
        body = mix(body, vec3<f32>(0.30, 0.68, 0.60) * lit * wave_shade, (1.0 - smoothstep(0.0, 1.1, d)) * 0.45);
    }

    // Sky reflection: the fog colour at the horizon (the hour's tint), cooler overhead, pulled toward
    // a teal-grey so a lilac dusk tints the lake instead of turning it purple.
    let r = reflect(-v, n_sky);
    let teal = vec3<f32>(0.46, 0.56, 0.58) * clamp(lit * 1.2, vec3<f32>(0.15), vec3<f32>(1.0));
    let horizon = mix(wow_light.fog_color.rgb, teal, select(0.4, 0.75, v2));
    let zenith = clamp(horizon * vec3<f32>(0.70, 0.86, 1.05), vec3<f32>(0.0), vec3<f32>(1.0));
    let sky_fb = mix(horizon, zenith, 0.35 + 0.65 * smoothstep(0.05, 0.8, abs(r.y)));
    // The dome's own gradient (dusk pinks and golds) pulled toward the teal-grey fallback so it never goes purple.
    var sky = mix(select(lake_sky(vec3<f32>(r.x, abs(r.y), r.z), sky_fb), lake_sky_refl(vec3<f32>(r.x, abs(r.y), r.z), sky_fb), refl_on), sky_fb, select(select(0.6, 0.8, v2), 0.15, refl_on)) * select(0.85, 1.0, refl_on);
    if (refl_on) {
        sky = lake_refl_mirror(sky, world_pos, v, slope_sky, gdist);
        // round 3 ("reflections look metallic"): the mirror is tinted by the water (teal body), flattened toward its own
        // luminance and capped, so it reads as a wet surface and not chrome.
        let sky_l = dot(sky, vec3<f32>(0.3, 0.5, 0.2));
        sky = mix(vec3<f32>(sky_l), sky, 0.78) * vec3<f32>(0.82, 0.95, 0.97);
        sky = mix(sky, body * 1.5 + vec3<f32>(0.05), 0.28);
        sky = min(sky, vec3<f32>(0.78));
    }
    var fres = clamp(0.06 + 0.85 * pow(1.0 - ndv, 3.0), 0.0, 1.0);
    if (refl_on) {
        // water-pass-1: ceiling 0.80 -> 0.60, so the teal body shows between the reflections (the lake read as grey glass).
        fres = clamp(0.05 + 0.44 * pow(1.0 - ndv, 3.4), 0.0, 0.23); // 2026-12-12: ceiling 0.34 -> 0.27 (PS16: reflections too bright, metallic) // 2026-12-11: ceiling 0.40 -> 0.34, reflections were "overly bright" (PS15) // teal see-through at the shore, a mirror far out
    }
    var rgb = mix(body, sky, fres);
    // Drop rings catch the sky: a pale lift on each ring.
    rgb += vec3<f32>(0.85, 0.92, 0.95) * min(rain_ring, 1.0) * 0.22 * clamp(lit.g + 0.2, 0.0, 1.0);

    // Sun glint: off the calmer sky normal, a tight lobe plus a soft streak, so the sun lays a glow
    // path rather than a band of white sparkles.
    let h = normalize(to_light + v);
    let nh = max(dot(n_sky, h), 0.0);
    // The shadow light is the moon at night (lab daynight.rs holds it at 12 degrees or more), so `to_light` alone made the
    // moon's glitter a low gold sun at midnight, as bright as at dusk (PS15 lake_night). Day-ness follows the VISIBLE sun:
    // gold only while it is up; after dark the path is the moon's, cool and a fraction as strong.
    var day_k = 1.0;
    if (dot(w.sky[5].xyz, w.sky[5].xyz) > 0.5) {
        day_k = smoothstep(-0.05, 0.06, normalize(w.sky[5].xyz).y);
    }
    let sun_up = smoothstep(0.0, 0.2, to_light.y) * mix(0.22, 1.0, day_k);
    let sun_col = mix(vec3<f32>(0.52, 0.62, 0.95), mix(vec3<f32>(1.0), wow_light.light_diffuse.rgb, 0.6), day_k);
    rgb += sun_col * (pow(nh, 260.0) * 0.55 + pow(nh, 90.0) * 0.08) * sun_up;
    // Glitter path: sparkles on the wave faces tilted at the sun, confined to a band toward the sun.
    let n_full = normalize(vec3<f32>(slope.x, 1.0, slope.y));
    let nhf = max(dot(n_full, h), 0.0);
    let az = max(dot(normalize(-v.xz + vec2<f32>(1e-5, 0.0)), normalize(to_light.xz + vec2<f32>(1e-5, 0.0))), 0.0);
    let band = pow(az, 9.0);
    let spark = pow(nhf, 160.0) * 3.6 + pow(nhf, 40.0) * 0.30; // water-pass-1: was 2.2 / 0.18
    rgb += mix(sun_col, vec3<f32>(1.0, 0.86, 0.55), 0.4) * spark * band * sun_up * (0.35 + 0.65 * open_k);
    // water-pass-2: under a low sun, a gold column on the water toward the sun, broken by the wave faces, with
    // hard sparkles on the faces tilted right at it (WoW Forever refs: the glitter path is the lake's main event).
    let low_sun = smoothstep(-0.05, 0.10, to_light.y) * (1.0 - smoothstep(0.40, 0.85, to_light.y)) * day_k;
    // Round 4 ("fragmented glints"): the column is wider (az^20, was ^48) and reads the swell and a quarter of the chop, not the
    // full ripple, so the waves tilted at the sun join into one coherent gold path with a few hard sparkles in it.
    let col2 = pow(az, select(20.0, 30.0, l2w && refl_on)) * low_sun * select(1.0, 0.62, l2w && refl_on); // LAB_LIGHT2: a narrower, quieter gold path (the gold area was about a third too big)
    let n_mid = normalize(vec3<f32>(s_big.x * 1.3 + s_fine.x * 0.25, 1.0, s_big.y * 1.3 + s_fine.y * 0.25));
    let nhm = max(dot(n_mid, h), 0.0);
    let rip2 = smoothstep(0.25, 0.75, pow(nhf, 10.0));
    let path_k = smoothstep(0.50, 0.95, pow(nhm, 5.0));
    let gold2 = vec3<f32>(1.0, 0.70, 0.36) * mix(vec3<f32>(1.0), wow_light.light_diffuse.rgb, 0.5);
    rgb = mix(rgb, gold2, col2 * (0.10 + 0.22 * path_k + 0.08 * rip2));
    rgb += vec3<f32>(1.0, 0.78, 0.45) * (pow(nhm, 36.0) * 0.38 + pow(nhf, 90.0) * 0.14) * col2 * select(1.0, 0.65, l2w && refl_on);

    // `WOW_WATER_PBR=1` (path.w 5): the water body lit by Bevy's own lighting, the path our glTF props and the
    // `WOW_TERRAIN_PBR` ground take, so the sun, cast shadows and ambient on the lake are the ones on the bank. Bevy's
    // screen-space reflections need deferred rendering, so the sky and scene mirror, the sun path and the glitter above
    // stay as built: only the body's share of the colour is swapped. `=full` (6) is the first pass, the whole surface
    // from Bevy (sky environment map and sun highlight; comparison). Default off.
    if (w.path.w > 4.5) {
        let full = w.path.w > 5.5;
        var pin = pbr_input_new();
        // The linear HDR frame (row 20.y): the body colour decoded, lit in linear light, encoded back for the mix below.
        let body_g = mix(shallow_c, deep_c, k);
        let lin_body = linear_frame_on();
        pin.material.base_color = vec4<f32>(select(body_g, frame_rgb(body_g), lin_body), 1.0);
        pin.material.perceptual_roughness = select(0.95, 0.12, full);
        pin.material.metallic = 0.0;
        pin.material.reflectance = vec3<f32>(select(0.0, 0.35, full));
        pin.frag_coord = in.clip_position;
        pin.world_position = in.world_position;
        pin.world_normal = vec3<f32>(0.0, 1.0, 0.0);
        pin.N = n_mid;
        pin.V = v;
        pin.is_orthographic = false;
        pin.flags = MESH_FLAGS_SHADOW_RECEIVER_BIT;
        var pl_raw = max(apply_pbr_lighting(pin).rgb, vec3<f32>(0.0));
        if (lin_body) {
            pl_raw = select(1.055 * pow(pl_raw, vec3<f32>(1.0 / 2.4)) - vec3<f32>(0.055), pl_raw * 12.92, pl_raw <= vec3<f32>(0.0031308));
        }
        let pl = clamp(pl_raw * 0.7, vec3<f32>(0.0), vec3<f32>(1.0));
        if (full) {
            rgb = pl;
        } else {
            // The linear HDR frame keeps the sun sparkles above 1 for the bloom; the gamma frame clamps.
            rgb = clamp(rgb + (pl * wave_shade - body) * (1.0 - fres), vec3<f32>(0.0), vec3<f32>(select(1.0, 16.0, lin_body)));
        }
    }

    // Lamp and window light reflected as vertical glow streaks: each point light mirrored below the
    // surface, matched against the view ray with a narrow horizontal and long vertical spread,
    // wobbled by the ripples.
    let cam = view.world_position.xyz;
    let e = normalize(world_pos - cam);
    let cam_h = max(cam.y - world_pos.y, 0.5);
    let count = min(u32(wow_light.point_count.x), 255u);
    var far_glow = vec3<f32>(0.0);
    for (var i = 0u; i < count; i = i + 1u) {
        let pr = wow_light.points[2u * i];
        // Far lamps (dusk-lights, colour row w = 1): a long warm column on the water under each light, broken by the ripples.
        let far_lamp = wow_light.points[2u * i + 1u].w > 0.5;
        // Every lamp mirrors as one long narrow streak under the light, broken by the ripples and
        // fading toward the camera. Near lamps (the first 48 rows) once had their own short soft
        // streak: it was wider than tall from 35 yd out and drew fat yellow ovals brighter than the
        // lamps themselves; they now share the far lamps' streak, thinner and at half strength.
        if (i >= 48u && !far_lamp) {
            continue;
        }
        let flp = vec3<f32>(pr.x, 2.0 * world_pos.y - pr.y, pr.z);
        let fto = flp - cam;
        let fdist = length(fto);
        if (fdist < select(5.0, 20.0, far_lamp) || fdist > select(170.0, 600.0, far_lamp)) {
            continue;
        }
        let fdl = fto / fdist;
        // Within ~14 degrees of the mirrored light: the streak is far narrower and shorter.
        if (dot(e, fdl) < 0.97) {
            continue;
        }
        let fright = normalize(cross(fdl, vec3<f32>(0.0, 1.0, 0.0)));
        let fq = e - fdl;
        let fay = fq.y + slope.y * 0.008;
        let rel = -fay; // below the mirrored light on screen = nearer the camera
        let width = select(clamp(0.25 / fdist, 0.0016, 0.0040), clamp(0.9 / fdist, 0.0022, 0.0055), far_lamp);
        let sx = width * (1.0 + clamp(rel, 0.0, 0.1) * 8.0);
        let fax = dot(fq, fright) + slope.x * select(0.012, 0.006, far_lamp);
        let col_w = exp(-0.5 * fax * fax / (sx * sx));
        let len_l = select(0.045, 0.03, far_lamp) + 0.012 * clamp(cam_h * 0.2, 0.0, 2.0);
        let down = select(exp(-0.5 * rel * rel / (0.0035 * 0.0035)), (1.0 - exp(-rel / 0.0025)) * exp(-rel / len_l), rel > 0.0);
        // Dashes: the wave slope breaks the column; a near streak is larger on screen, so its
        // dashes are spaced wider and cut deeper.
        let dash = select(190.0, 520.0, far_lamp);
        let broken = mix(select(0.12, 0.35, far_lamp), 1.0, smoothstep(-0.2, 0.6, sin(fay * dash + slope.y * 70.0 + slope.x * 35.0)));
        let fade = select(
            smoothstep(5.0, 18.0, fdist) * (1.0 - smoothstep(90.0, 170.0, fdist)) * 0.5,
            (1.0 - smoothstep(380.0, 600.0, fdist)) * smoothstep(40.0, 170.0, fdist),
            far_lamp,
        );
        far_glow += wow_light.points[2u * i + 1u].rgb * (col_w * down * broken * fade);
    }
    rgb += min(far_glow * 0.16, vec3<f32>(0.9)); // FARGLOW (0.30 -> 0.21: reflections overpowered their lights, PS16)

    // Opacity: clear shallows, solid depths, more mirror-like at grazing angles.
    var alpha = mix(0.3, 0.92, k);
    alpha = alpha + (1.0 - alpha) * fres * 0.7;

    // Shore foam: a ragged band in the shallows that breathes in and out.
    // R09 (2026-12-16): a lake's shallows run a yard or more out from its banks, so the sea's foam reach (up to 0.9 yd of
    // depth) whitened half the lake; a lake reads its foam over a third of the depth and keeps it a pale water tint.
    let is_sea = w.kind.y > 0.5;
    let foam = shore_foam(in.uv, t, d * select(3.0, 1.0, is_sea)) * select(0.7, 1.0, is_sea);
    let foam_c = select(mix(rgb, vec3<f32>(0.86, 0.92, 0.91), 0.7), vec3<f32>(0.92, 0.97, 0.97), is_sea);
    rgb = mix(rgb, foam_c * mix(0.78, 1.0, lit.g), foam);
    alpha = max(alpha, foam * 0.92);

    // Soft waterline: fade to nothing as the surface meets the ground.
    alpha = alpha * smoothstep(0.0, 0.30, d + foam * 0.06); // depth fade (was 0.10): clear shallows melt into the bank
    alpha = alpha * ground_fade(in.clip_position);

    // Aerial haze: far water dissolves into the sky colour (warmer toward the sun) well before the fog wall.
    let haze_k = smoothstep(90.0, 600.0, gdist) * 0.75;
    let haze_c = mix(wow_light.fog_color.rgb, sun_col * vec3<f32>(1.0, 0.92, 0.72), pow(az, 8.0) * 0.45 * sun_up);
    rgb = mix(rgb, haze_c, haze_k);
    alpha = mix(alpha, 1.0, haze_k);

    rgb = apply_fog(rgb, world_pos, in.room_fog);
    if (refl_on) {
        // The transmissive phase draws without blending: composite over the opaque copy here.
        let dims = vec2<f32>(textureDimensions(view_transmission_texture));
        let here = in.clip_position.xy / dims;
        return vec4<f32>(mix(scene_at(here), rgb, clamp(alpha, 0.0, 1.0)), 1.0);
    }
    return vec4<f32>(rgb, clamp(alpha, 0.0, 1.0));
}

// The reflective lake's mirror (`refl_on`): `sky` (the dome gradient along the swell-bent ray) is the
// fallback; where the opaque copy holds world (far shore, hills, trees, village) it is mirrored in,
// off a ripple normal flattened with the view's elevation (the old mirror bent the scene because raw
// ripples swung the sample), with only a small vertical wobble. Sky pixels in the copy are the clear
// colour (near black) and keep the dome gradient.
const REFL_SHORE_YD: f32 = 110.0;

// The dome the camera sees at dusk is violet overhead (gen_dusk_sky.py), while the Light.dbc stops stay orange-pink all
// the way up: pull the mirrored dome toward violet with elevation when the sun is low, and dim it a little.
fn lake_sky_refl(dir: vec3<f32>, fallback: vec3<f32>) -> vec3<f32> {
    let base = lake_sky(dir, fallback);
    if (dot(w.sky[5].xyz, w.sky[5].xyz) < 0.5) {
        return base;
    }
    let sy = normalize(w.sky[5].xyz).y;
    let golden = (1.0 - smoothstep(0.05, 0.40, sy)) * smoothstep(-0.25, -0.02, sy);
    let violet = vec3<f32>(0.30, 0.25, 0.44);
    return mix(base, violet, smoothstep(0.05, 0.40, max(dir.y, 0.0)) * golden * 0.75) * mix(1.0, 0.8, golden);
}

// 1 for a world texel, 0 for one that reads as the sky dome (see water-pass-4 in `lake_refl_mirror`).
fn mirror_not_sky(c: vec3<f32>, dome: vec3<f32>) -> f32 {
    let lum = dot(c, vec3<f32>(0.30, 0.55, 0.15));
    let like_dome = 1.0 - smoothstep(0.10, 0.26, length(c - dome));
    let blue = smoothstep(0.10, 0.24, c.b - max(c.r, c.g)) * smoothstep(0.30, 0.50, lum);
    // water-pass-5: "pale" is judged against the dome's own brightness, so the pink dusk clouds (dimmer than a noon sky)
    // count as sky too (combined-build-5: three pale patches left at dusk).
    let dome_lum = max(dot(dome, vec3<f32>(0.30, 0.55, 0.15)), 0.25);
    let pale = smoothstep(0.80, 0.98, lum / dome_lum) * (1.0 - smoothstep(0.14, 0.30, max(c.r, max(c.g, c.b)) - min(c.r, min(c.g, c.b))));
    return 1.0 - max(like_dome, max(blue, pale));
}

fn lake_refl_mirror(sky: vec3<f32>, world_pos: vec3<f32>, v: vec3<f32>, slope: vec2<f32>, gd: f32) -> vec3<f32> {
    let graze = clamp(v.y * 5.0, 0.08, 1.0);
    let r = reflect(-v, normalize(vec3<f32>(slope.x * graze * 0.5, 1.0, slope.y * graze * 0.5)));
    // Where the mirrored ray meets the far shore: a pixel at ground distance gd sees, along the reflected ray,
    // height (D - gd) * h / gd at the shore's distance D, so tall shore objects mirror into the near water
    // and the shore's foot into the far water (a fixed run along the ray put every building's mirror at the foot).
    let rxz_len = max(length(r.xz), 1e-3);
    let run = max(REFL_SHORE_YD - gd, 25.0) / rxz_len;
    let clip = position_world_to_clip(world_pos + r * run);
    let ndc = clip.xy / max(clip.w, 1e-4);
    let vp_uv = vec2<f32>(ndc.x * 0.5 + 0.5, 0.5 - ndc.y * 0.5);
    let dims = vec2<f32>(textureDimensions(view_transmission_texture));
    let suv = (view.viewport.xy + vp_uv * view.viewport.zw) / dims;
    // water-pass-1: the ripple shifts the tap (most at a grazing eye), so a sky gap between mirrored trees no longer
    // lies on the water as a hard-edged flat patch.
    let suv_c = clamp(suv + slope * vec2<f32>(0.020, 0.030) * (1.0 - 0.6 * graze), vec2<f32>(0.0), vec2<f32>(1.0));
    // Two taps a few pixels apart vertically soften the mirror's edges and stretch it a little, as ripples do.
    let scene = 0.5 * (scene_at(suv_c + vec2<f32>(0.0, -0.004)) + scene_at(suv_c + vec2<f32>(0.0, 0.004)));
    // water-pass-3 (2026-12-06): the scene-or-sky choice was one tap, so a sky gap between mirrored trees lay on the lake
    // as a flat blue patch with a hard edge. Eight more taps in two rings (2% and 4.5% of the screen) vote on how much
    // scene there is around the mirror point, so the mirror fades into the sky fallback over a wide soft band, and the
    // scene colour near that band is the ring's average (no single dark texel beside flat sky).
    // water-pass-4: the copy also holds the drawn sky dome, so the sky above the hills mirrored onto the lake as a bright
    // flat patch with the ridge line as its hard edge (proof combined-build-4: gone with WOW_WATER_REFL=0). A mirrored
    // texel that matches the dome's colour along the reflected ray, or is bright and clearly blue, counts as sky and
    // falls back to the lake's own toned sky like an empty texel does.
    let dome = lake_sky(vec3<f32>(r.x, abs(r.y), r.z), sky);
    let p0 = smoothstep(0.001, 0.006, max(scene.r, max(scene.g, scene.b))) * mirror_not_sky(scene, dome);
    var ring_rgb = scene * p0;
    var ring_w = p0;
    // water-pass-7: the darkest tap around the mirror point (see the cap below).
    var ring_lo = mix(1.0, dot(scene, vec3<f32>(0.30, 0.55, 0.15)), smoothstep(0.001, 0.006, max(scene.r, max(scene.g, scene.b))));
    for (var i = 0; i < 8; i = i + 1) {
        let ang = f32(i) * 0.7853982 + 0.39;
        let rad = select(0.020, 0.045, (i & 1) == 1);
        let o = vec2<f32>(cos(ang), sin(ang) * 1.6) * rad;
        let c = scene_at(clamp(suv_c + o, vec2<f32>(0.0), vec2<f32>(1.0)));
        let pc = smoothstep(0.001, 0.006, max(c.r, max(c.g, c.b))) * mirror_not_sky(c, dome);
        ring_rgb += c * pc;
        ring_w += pc;
        // empty texels (nothing drawn there) do not count as dark neighbours
        ring_lo = min(ring_lo, mix(1.0, dot(c, vec3<f32>(0.30, 0.55, 0.15)), smoothstep(0.001, 0.006, max(c.r, max(c.g, c.b)))));
    }
    let cover = ring_w / 9.0;
    let ring_mean = ring_rgb / max(ring_w, 1e-3);
    let scene_soft = mix(ring_mean, scene, p0 * smoothstep(0.55, 1.0, cover));
    let w_scene = smoothstep(0.10, 0.90, cover)
        * smoothstep(0.0, 0.04, suv.y) * smoothstep(1.0, 0.96, suv.y)
        * smoothstep(0.0, 0.02, suv.x) * smoothstep(1.0, 0.98, suv.x)
        * select(0.0, 1.0, clip.w > 0.0 && r.y > 0.0);
    // water-pass-6 (2026-12-07, proof combined-build-6): the colour test for mirrored sky is not reliable (the painted dome
    // drifts, so patches came back at dusk and in threes at noon). Hue-free rule on top of it: nothing in the mirror may be
    // much brighter than the lake's own toned sky, so a mirrored sky gap sinks into its surroundings whatever its colour.
    // Lamps and windows keep their own streak path (`glow`), which is added outside this function.
    let sky_l = dot(sky, vec3<f32>(0.30, 0.55, 0.15));
    let sc_l = dot(scene_soft, vec3<f32>(0.30, 0.55, 0.15));
    let cap = sky_l * 1.15 + 0.03;
    let capped0 = mix(scene_soft, sky, smoothstep(cap, cap * 1.45 + 0.02, sc_l));
    // water-pass-7 (2026-12-07, proof real-sky-1 water-dusk): at dusk the lake's own sky tone is bright, so the cap above
    // lets a mirrored gap between dark hills through as a pale hard-edged patch. Second cap from the neighbourhood: a
    // mirror texel may be at most about 2.4x its darkest neighbour within 4.5% of the screen; above that it is dimmed
    // toward that level (not swapped for sky), so thin bright gaps sink into the dark mirror around them.
    let capped = capped0;
    let out0 = mix(sky, capped * vec3<f32>(0.85, 0.92, 0.97), w_scene * 0.9);
    // Applied to the result, so it also holds where the patch is the sky fallback itself.
    let o_l = dot(out0, vec3<f32>(0.30, 0.55, 0.15));
    let cap2 = ring_lo * 2.4 + 0.035;
    return out0 * min(1.0, mix(1.0, cap2 / max(o_l, 1e-3), smoothstep(cap2, cap2 * 1.5, o_l)));
}

// R09 (2026-12-16): the water thins out over the real ground under it, read from the camera's depth prepass, so a liquid
// cell that runs past the waterline (installed terrain differs from the generator's by up to a yard on the lake bank)
// melts into the bank instead of ending on a straight cell edge outlined in foam. 1 without a depth prepass.
fn ground_fade(clip: vec4<f32>) -> f32 {
    var k = 1.0;
    @if(DEPTH_PREPASS) {
        // The last argument is the mip level on a plain prepass and the sample on a multisampled one: 0 for both.
        let sd = textureLoad(depth_prepass_texture, vec2<i32>(clip.xy), 0);
        if (sd > 0.0) {
            let gap = depth_ndc_to_view_z(clip.z) - depth_ndc_to_view_z(sd);
            k = smoothstep(0.0, 0.6, gap);
        }
    }
    return k;
}

fn shore_foam(uv: vec2<f32>, t: f32, d: f32) -> f32 {
    let fn1 = nmap(uv * 1.1 + vec2<f32>(0.006, -0.004) * t, 3.0, 5.0).b;
    let fn2 = nmap(uv * 3.1 + vec2<f32>(-0.01, 0.008) * t, 5.0, 17.0).b;
    let breathe = 0.5 + 0.5 * sin(t * 1.1 + fn1 * 6.2832);
    // 2026-12-11 (render lane, PS15: "abrupt shorelines"): a wider breathing band (0.28 to 0.58 yd of depth, was 0.16 to 0.33),
    // plus a thinner broken wash line trailing behind it, so the water edge is a soft foamy margin and not a clean cut.
    let reach = 0.42 + 0.46 * breathe; // 2026-12-12 (PS16 dusk: shore foam missing): wider again
    let band = 1.0 - smoothstep(0.0, reach, d);
    let wash_reach = reach * 1.9;
    let wash = (1.0 - smoothstep(reach * 1.25, wash_reach, d)) * smoothstep(reach * 0.9, reach * 1.25, d);
    let lead = smoothstep(0.45, 0.62, band * 0.95 + (fn1 * 0.5 + fn2 * 0.5 - 0.5) * 1.1);
    let trail = smoothstep(0.62, 0.80, wash * 0.9 + (fn2 - 0.5) * 0.9) * 0.55;
    return max(lead, trail);
}

// The frame's encoding back to gamma: the transmission copy holds linear light on the HDR lane.
fn frame_to_gamma(c: vec3<f32>) -> vec3<f32> {
    let l = clamp(c, vec3<f32>(0.0), vec3<f32>(1.0));
    if (!linear_frame_on()) {
        return l;
    }
    return select(1.055 * pow(l, vec3<f32>(1.0 / 2.4)) - 0.055, l * 12.92, l <= vec3<f32>(0.0031308));
}

fn scene_at(uv: vec2<f32>) -> vec3<f32> {
    return frame_to_gamma(textureSampleLevel(view_transmission_texture, view_transmission_sampler, uv, 0.0).rgb);
}

// The dome's colour along `dir`, after `sky.wgsl::painted_sky` (gradient from the SkyColor stops,
// a gold glow around the sun, the golden-hour warm band on the sun's side), without clouds or
// stars. `fallback` until the stops arrive.
fn lake_sky(dir: vec3<f32>, fallback: vec3<f32>) -> vec3<f32> {
    if (dot(w.sky[5].xyz, w.sky[5].xyz) < 0.5) {
        return fallback;
    }
    let sun = normalize(w.sky[5].xyz);
    let h = max(dir.y, 0.0);
    let hor = mix(w.sky[4].rgb, w.sky[3].rgb, 0.35);
    var col = mix(hor, w.sky[2].rgb, 1.0 - exp(-h * 7.0));
    col = mix(col, mix(w.sky[1].rgb, w.sky[0].rgb, 0.6), smoothstep(0.12, 0.65, h));
    col = mix(col, w.sky[0].rgb, smoothstep(0.55, 1.0, h));
    let fwd = max(dot(dir, sun), 0.0);
    let mie = pow(fwd, 6.0) * 0.30 + pow(fwd, 40.0) * 0.35;
    col = mix(col, vec3<f32>(1.0, 0.80, 0.50), clamp(mie, 0.0, 0.85) * smoothstep(-0.12, 0.02, sun.y));
    let golden = (1.0 - smoothstep(0.05, 0.40, sun.y)) * smoothstep(-0.25, -0.02, sun.y);
    let side = dot(normalize(sun.xz + vec2<f32>(1e-5, 0.0)), normalize(dir.xz + vec2<f32>(1e-5, 0.0))) * 0.5 + 0.5;
    let warm = mix(vec3<f32>(0.62, 0.62, 0.72), vec3<f32>(1.0, 0.64, 0.30), pow(side, 1.6));
    return mix(col, warm, exp(-h * 4.5) * golden * (0.25 + 0.45 * pow(side, 3.0)));
}

// Lamp light as a ~2200 K amber of the same brightness.
fn amber(c: vec3<f32>) -> vec3<f32> {
    return vec3<f32>(1.0, 0.58, 0.22) * dot(c, vec3<f32>(0.30, 0.55, 0.15)) * 1.5;
}

// ── The painted lake (`path.w` = 1, our own packs' water) ────────────────────────────────────
//
// The launcher painting's lake: deep teal, near-mirror, reflecting the dusk sky and the dark
// hills and village, with long gold streaks under lit windows and lamps and a soft sun path.
// The material draws in Bevy's transmissive phase (opaque, `specular_transmission` > 0), so
// `view_transmission_texture` holds the opaque scene behind and around the water. That copy gives
// both halves of the look:
//   reflection  screen-space: the reflected ray's target re-projected into the copy. The eye is
//               ~2 yd above the water and everything mirrored is 40+ yd away, so a point a fixed
//               run along the ray (never nearer than 1.5x the water's own distance, so it stays
//               above the horizon) stands in for a depth march. The sky draws after the world
//               (`sky_order`), so the copy is the black clear colour there; those pixels, and rays
//               leaving the frame, take the dome's own gradient (`lake_sky`, off the synced
//               SkyColor stops and sun).
//   sun path    a gold glitter column under the sun, toward the camera; lamp streaks are amber.
//   blend       the shader composites over the copy itself (`mix(behind, water, alpha)`), since
//               the transmissive phase does not alpha-blend.
// The ripple normal fades toward flat with distance: at grazing angles the raw normal map turned
// the reflected ray's tiny vertical component into horizontal corrugated stripes.
fn painted_lake(in: LiquidVsOut) -> vec4<f32> {
    let t = anim_time();
    let world_pos = in.world_position.xyz;
    let cam = view.world_position.xyz;
    let d = max(in.depth * 255.0 / max(w.path.z, 1.0) - 0.12, 0.0);
    let gd = max(distance(cam.xz, world_pos.xz), 1.0);

    // Ripple: a gentle swell and a little chop, both flattened with distance (anti-banding).
    let near = 1.0 - smoothstep(8.0, 45.0, gd);
    let m1 = nmap(in.uv * 0.42 + vec2<f32>(0.011, 0.005) * t, 4.0, 0.0);
    let m2 = nmap(in.uv * 1.7 + vec2<f32>(-0.019, 0.012) * t, 6.0, 11.0);
    let s_big = (m1.xy - 0.5) * mix(0.05, 0.22, near);
    let s_fine = (m2.xy - 0.5) * mix(0.0, 0.08, near);
    let slope = s_big + s_fine;
    let n = normalize(vec3<f32>(slope.x, 1.0, slope.y));

    let v = normalize(cam - world_pos);
    let ndv = clamp(dot(n, v), 0.0, 1.0);
    let to_light = -normalize(wow_light.light_sun.xyz);
    let lit = clamp(wow_light.light_ambient.rgb + wow_light.light_diffuse.rgb * 0.55, vec3<f32>(0.1), vec3<f32>(1.0));

    // The mirror's normal: the slope scaled by the view's elevation. Far out the reflected ray is
    // only ~0.02 above level, so even a flattened ripple swung the sample between bright walls and
    // dark roofs and drew white-grey horizontal bars across the far water.
    let graze = clamp(v.y * 5.0, 0.08, 1.0);
    let r = reflect(-v, normalize(vec3<f32>(slope.x * graze, 1.0, slope.y * graze)));
    let rxz = r.xz + vec2<f32>(1e-4, 0.0);
    let lxz = to_light.xz + vec2<f32>(1e-4, 0.0);
    let sunward = pow(max(dot(normalize(rxz), normalize(lxz)), 0.0), 4.0);
    let fog = wow_light.fog_color.rgb;
    let sky_far = fog * vec3<f32>(0.80, 0.80, 0.95);
    let sky_sun = clamp(fog * vec3<f32>(1.45, 0.90, 0.60) + vec3<f32>(0.10, 0.03, 0.0), vec3<f32>(0.0), vec3<f32>(1.0));
    let sky = lake_sky(r, mix(sky_far, sky_sun, sunward * 0.8));

    // Screen-space reflection: project a point along the reflected ray into the opaque copy.
    let run = max(80.0, 1.5 * gd);
    let clip = position_world_to_clip(world_pos + r * run);
    let ndc = clip.xy / max(clip.w, 1e-4);
    let vp_uv = vec2<f32>(ndc.x * 0.5 + 0.5, 0.5 - ndc.y * 0.5);
    let dims = vec2<f32>(textureDimensions(view_transmission_texture));
    let suv = (view.viewport.xy + vp_uv * view.viewport.zw) / dims;
    let suv_c = clamp(suv, vec2<f32>(0.0), vec2<f32>(1.0));
    // Two taps a few pixels apart vertically soften the mirror's edges.
    var refl_scene = 0.5 * (scene_at(suv_c + vec2<f32>(0.0, -0.003)) + scene_at(suv_c + vec2<f32>(0.0, 0.003)));
    // Warm-bright texels (lit windows, lanterns) smear into vertical columns: four taps above and
    // below the mirror point, kept only where they are bright and amber.
    var smear = vec3<f32>(0.0);
    for (var j = 0; j < 4; j = j + 1) {
        let o = select(0.02, 0.045, j == 0 || j == 3) * select(1.0, -1.0, j < 2);
        let c = scene_at(clamp(suv_c + vec2<f32>(0.0, o), vec2<f32>(0.0), vec2<f32>(1.0)));
        let lw = smoothstep(0.16, 0.42, dot(c, vec3<f32>(0.30, 0.55, 0.15)))
            * smoothstep(0.95, 1.25, c.r / (c.b + 0.02));
        smear += amber(c) * lw * select(0.95, 0.55, abs(o) > 0.03);
    }
    // Lit glass (lanterns, windows) mirrors as warm gold, not white.
    let lum = dot(refl_scene, vec3<f32>(0.30, 0.55, 0.15));
    refl_scene = mix(refl_scene, min(amber(refl_scene) * 0.7, vec3<f32>(1.0)), smoothstep(0.55, 0.9, lum));
    // shortcut: the sky is the near-black clear colour in the copy; a true-black world pixel would
    // read as sky. A depth prepass would tell them apart, if the camera ever gains one.
    let scene_w = smoothstep(0.001, 0.006, max(refl_scene.r, max(refl_scene.g, refl_scene.b)))
        * smoothstep(0.0, 0.04, suv.y) * smoothstep(1.0, 0.96, suv.y)
        * smoothstep(0.0, 0.02, suv.x) * smoothstep(1.0, 0.98, suv.x);
    // The mirror is a little greener than the world above it (the painting's teal lake), and hazed
    // toward the fog: the lab's mist layers draw after the copy, so they are not in it.
    // Mid-distance mirror contrast is pulled toward a soft mean (r6: "metallic and fragmented").
    let mirror = mix(sky, refl_scene, scene_w);
    let mean = vec3<f32>(dot(mirror, vec3<f32>(0.30, 0.55, 0.15)));
    let calm = 0.20 + 0.15 * smoothstep(20.0, 90.0, gd);
    let refl = mix(mix(mirror, mean * vec3<f32>(0.85, 1.0, 1.02), calm), fog, 0.15) * vec3<f32>(0.95, 1.0, 1.0);

    // Body: dark teal by depth.
    let k = 1.0 - exp(-d / 1.3);
    var body = mix(vec3<f32>(0.07, 0.25, 0.27), vec3<f32>(0.03, 0.12, 0.14), k) * lit;
    // Lighter, greener shallows so the water meets the bank without a dark strip.
    body = mix(body, vec3<f32>(0.20, 0.32, 0.28) * lit, (1.0 - smoothstep(0.0, 0.9, d)) * 0.7);
    // One step less mirror than W5 (playtest: "slightly too reflective").
    let fres = clamp(0.30 + 0.48 * pow(1.0 - ndv, 4.0), 0.0, 0.76);
    var rgb = mix(body, refl, fres);

    // Sun path: broad warm lobes off the calm normal.
    let h = normalize(to_light + v);
    let nh = max(dot(n, h), 0.0);
    let sun_up = smoothstep(0.0, 0.2, to_light.y);
    let warm = mix(vec3<f32>(1.0), wow_light.light_diffuse.rgb, 0.6) * vec3<f32>(1.0, 0.80, 0.52);
    rgb += warm * (pow(nh, 120.0) * 0.30 + pow(nh, 18.0) * 0.06) * sun_up;
    // Sun glitter path: a soft gold column on the water under the sun, toward the camera, broken
    // into sparkles by the raw (unflattened) chop. Painterly, not physical: a near-mirror would
    // only show the sun's disc.
    let sun_dir = select(to_light, normalize(w.sky[5].xyz), dot(w.sky[5].xyz, w.sky[5].xyz) > 0.5);
    let az = max(dot(normalize(-v.xz + vec2<f32>(1e-5, 0.0)), normalize(sun_dir.xz + vec2<f32>(1e-5, 0.0))), 0.0);
    // ~3.5 degrees wide (`pow(az, 360)`), orange-gold, and only on ripple faces tilted to the sun,
    // so the path reads as broken highlights rather than a solid stripe.
    let column = pow(az, 360.0) * smoothstep(-0.05, 0.10, sun_dir.y);
    let chop = (m2.xy - 0.5) * 1.1;
    let ng = normalize(vec3<f32>(chop.x, 1.0, chop.y));
    let hs = normalize(sun_dir + v);
    let rip = smoothstep(0.3, 0.8, pow(max(dot(ng, hs), 0.0), 12.0));
    let glit = pow(max(dot(ng, hs), 0.0), 60.0);
    let gold = mix(lake_sky(normalize(sun_dir * vec3<f32>(1.0, 0.25, 1.0)), vec3<f32>(1.0, 0.62, 0.32)), vec3<f32>(1.0, 0.56, 0.24), 0.5)
        * vec3<f32>(1.0, 0.80, 0.55);
    rgb = mix(rgb, gold, column * 0.22 * (0.25 + 0.75 * rip));
    rgb += vec3<f32>(1.0, 0.58, 0.25) * glit * column * 0.5;

    // Lamp and window streaks: each point light mirrored below the surface, matched against the
    // view ray. Streak length is fixed in yards: d(ground) = gd^2 / h * d(e.y), so sigma_y =
    // L * h / gd^2 (L = 28 yd either side); width ~0.6 yd with a slow wobble, amber (~2200 K).
    let e = -v;
    let cam_h = max(cam.y - world_pos.y, 0.5);
    let count = min(u32(wow_light.point_count.x), 24u);
    var glow = vec3<f32>(0.0);
    for (var i = 0u; i < count; i = i + 1u) {
        let pr = wow_light.points[2u * i];
        let lp = vec3<f32>(pr.x, 2.0 * world_pos.y - pr.y, pr.z);
        let to_l = lp - cam;
        let dist = length(to_l);
        if (dist < 1.0 || distance(lp.xz, world_pos.xz) > 260.0) {
            continue;
        }
        let dl = to_l / dist;
        if (dot(e, dl) < 0.5) {
            continue;
        }
        let right = normalize(cross(dl, vec3<f32>(0.0, 1.0, 0.0)));
        let q = e - dl;
        let sy = clamp(5.0 * cam_h / (gd * gd), 0.01, 0.06);
        let sx = clamp(0.6 / dist, 0.002, 0.03);
        let axp = dot(q, right) + s_fine.x * 0.05 + 0.25 * sx * sin(t * 1.7 + world_pos.z * 0.9);
        let ayp = q.y + s_big.y * 0.03;
        var streak = exp(-0.5 * axp * axp / (sx * sx)) * exp(-0.5 * ayp * ayp / (sy * sy));
        streak = streak * (0.80 + 0.20 * sin(gd * 0.8 - t * 1.4 + f32(i)));
        // Far lamps (the village, 150-250 yd) stay readable as columns, as painted.
        // Dusk-lights far lamps (colour row w = 1): nothing inside 60 yd (the real flame and ground pool do that job; the boosted
        // streak blobbed up there), full strength from 170 yd.
        let near_fade = select(1.0, smoothstep(60.0, 170.0, dist), wow_light.points[2u * i + 1u].w > 0.5);
        glow += amber(wow_light.points[2u * i + 1u].rgb) * streak * clamp(dist / 40.0, 1.0, 4.0) * near_fade;
    }
    rgb += (min(glow, vec3<f32>(1.5)) * 0.9 + min(smear, vec3<f32>(1.2)) * max(fres, 0.5) * 1.2) * 0.85;

    // Opacity: see-through shallows, a mirror in the deep and at grazing angles.
    var alpha = mix(0.55, 0.95, k);
    alpha = alpha + (1.0 - alpha) * fres;

    // Shore foam: a soft grey-teal wash, capped well under white.
    // Foam only near the camera: out on the lake the shoals' foam drew as white-grey horizontal
    // bars across the mirror (G6 raters).
    let foam = shore_foam(in.uv, t, d) * near;
    rgb = mix(rgb, vec3<f32>(0.55, 0.64, 0.64) * clamp(lit.g, 0.3, 0.9), foam * 0.5);
    alpha = max(alpha, foam * 0.7);
    // A wide fade (0.45 yd of depth), so the water thins onto the sand instead of ending on a line.
    alpha = clamp(alpha * smoothstep(0.0, 0.45, d + foam * 0.06) * ground_fade(in.clip_position), 0.0, 1.0);
    // Shoreline: a thin soft foam line in the shallowest few cm, its reach broken by noise, and
    // the sand under the thin water darkened as wet; both are 0 at d = 0, so no hard cut.
    let ln = nmap(in.uv * 2.3 + vec2<f32>(0.004, 0.007) * t, 3.0, 7.0).b;
    let line = smoothstep(0.0, 0.03, d) * (1.0 - smoothstep(0.06, 0.18 + 0.12 * ln, d)) * mix(0.35, 1.0, near);
    rgb = mix(rgb, vec3<f32>(0.80, 0.84, 0.82) * clamp(lit.g * 1.1, 0.35, 0.95), line * 0.7);
    alpha = max(alpha, line * 0.6);
    let wet = smoothstep(0.0, 0.04, d) * (1.0 - smoothstep(0.10, 0.6, d));

    rgb = apply_fog(rgb, world_pos, in.room_fog);
    // Composite over the copy (the transmissive phase draws without blending).
    let here = in.clip_position.xy / dims;
    return vec4<f32>(mix(scene_at(here) * (1.0 - 0.08 * wet), rgb, alpha), 1.0);
}

// Every arm below writes gamma under straight alpha; the exit decodes once on the linear lane.
@fragment
fn fragment(in: LiquidVsOut) -> @location(0) vec4<f32> {
    let c = fragment_gamma(in);
    return vec4<f32>(frame_rgb(c.rgb), c.a);
}

fn fragment_gamma(in: LiquidVsOut) -> vec4<f32> {
    // The far-clip wall, as terrain and models: discard beyond `fog_params.w` (0 disables it).
    if (wow_light.fog_params.w > 0.0) {
        let clip_z = -(view.view_from_world * vec4<f32>(in.world_position.xyz, 1.0)).z;
        if (clip_z > wow_light.fog_params.w) {
            discard;
        }
    }

    if (w.path.y > 0.5 && w.path.x < 0.5 && w.kind.x < 0.5) {
        return stylized_water(in);
    }

    // The animated frame; `view.mip_bias` is the render-scale LOD compensation, 0 at native.
    let detail = textureSampleBias(
        frames,
        frames_samp,
        apply_scroll(in.uv),
        frame_layer(),
        view.mip_bias,
    );

    // Magma/slime: the sheet is the opaque body, unmodulated (the ADT vertex has no colour, the WMO
    // one is `0xffffffff`) and unlit (lighting off on both paths), but fogged.
    if (w.kind.x > 0.5) {
        return vec4<f32>(apply_fog(detail.rgb, in.world_position.xyz, in.room_fog), 1.0);
    }

    // V, from the authored depth byte CPU-side: clamp(byte/42) on river/lake (LUT `0xc81768`,
    // `0x68d790`, saturating near 5 yd), clamp(byte/255) on ocean (LUT `0xc7fcd8`,
    // `0x68d690`), both built in `0x68c4c0`. One V indexes colour and alpha alike.
    let depth = clamp(in.depth, 0.0, 1.0);
    var shallow = wow_light.water_river[0];
    var deep = wow_light.water_river[1];
    if (w.kind.y > 0.5) {
        shallow = wow_light.water_ocean[0];
        deep = wow_light.water_ocean[1];
    }
    // ---- The WMO water arms: opacity is the per-vertex authored byte through the zone's linear
    // alpha ramp, carried in `in.depth`.
    let vtx_alpha = mix(shallow.w, deep.w, depth);
    if (w.path.x > 1.5) {
        // ---- WMO interior (`0x6b6420`): fixed-function whatever the CVars (`[0xc9607c]` unread),
        // lighting off (`0x0e = 0`), fog on (`0x0f = 1`), combine preset `(0x1f, 3)`:
        //     rgb = clamp(Cf + Ct)      alpha = clamp(Af + At)
        // Cf is the pool's raw `MOMT.diffColor`; the vertex has no normal, so no sun and no sheen.
        // Preset 3 is `GL_ADD` through `GL_COMBINE` on both channels (`COMBINE_ALPHA` at
        // `0x85c2fc`), so the ripple adds to the pool's opacity rather than multiplying it.
        let body = clamp(in.vcolor.rgb + detail.rgb, vec3<f32>(0.0), vec3<f32>(1.0));
        return vec4<f32>(
            apply_fog(body, in.world_position.xyz, in.room_fog),
            clamp(vtx_alpha + detail.a, 0.0, 1.0),
        );
    }
    if (w.path.x > 0.5) {
        // ---- WMO exterior (`0x6b6630`): `Shaders\Pixel\MapObjExtWater0.bls` (bound `0x6b6654`),
        // the shader leg of the `[0xc9607c]` gate:
        //     rgb = primary.rgb + detail.rgb + secondary·detail.a      alpha = primary.a
        // No `+0.25`, which is the ADT program's own. Lighting is on (`0x0e` never set), so
        // primary = band · clamp(ambient + diffuse·max(N·L, 0)), the band one flat colour for
        // every nibble: the deep river row, `LightIntBand` sub-17 (`water_river[1]`), an immediate
        // at `0x6b66be`. A DayNight slot is not a sub: `0x6d64d0` moves sub-8 out to `+0x4c`, so
        // the kernel's slot 16 is sub-17.
        let n_ext = normalize(in.world_normal);
        let to_light_ext = -normalize(wow_light.light_sun.xyz);
        let primary_ext = clamp(
            wow_light.light_ambient.rgb + wow_light.light_diffuse.rgb
                * max(dot(n_ext, to_light_ext), 0.0),
            vec3<f32>(0.0),
            vec3<f32>(1.0),
        ) * deep.rgb;
        let rgb_ext = primary_ext + detail.rgb + in.secondary_vtx * detail.a;
        // Alpha is `fragment.color.primary` alone: the bound program bypasses the texture
        // environment, so the interior arm's `+ At` does not apply.
        return vec4<f32>(apply_fog(rgb_ext, in.world_position.xyz, in.room_fog), vtx_alpha);
    }

    // The ADT arm. `primary`: the lit white vertex.
    let n = normalize(in.world_normal);
    let to_light = -normalize(wow_light.light_sun.xyz);
    let ndotl = max(dot(n, to_light), 0.0);
    let primary = clamp(
        wow_light.light_ambient.rgb + wow_light.light_diffuse.rgb * ndotl,
        vec3<f32>(0.0),
        vec3<f32>(1.0),
    );

    let secondary = in.secondary_vtx;

    // colorTex: the stage-0 depth swatch.
    let swatch = swatch_at(shallow, deep, depth, w.kind.y > 0.5);

    // The `ocean0_s.bls` combine.
    var rgb = primary * swatch.rgb + detail.rgb + (secondary + vec3<f32>(0.25)) * detail.a;

    // `colorTex.a`, over the same V as the colour: deeper water is more opaque.
    let alpha = swatch.w;

    rgb = apply_fog(rgb, in.world_position.xyz, in.room_fog);

    // Raw gamma out; alpha blends in gamma space like the reference's bytes.
    return vec4<f32>(rgb, alpha);
}
