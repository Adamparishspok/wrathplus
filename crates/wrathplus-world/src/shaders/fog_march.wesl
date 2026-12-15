// Marched fog with sun shafts (`fog_march.rs`). Two entries:
//   fs_march      half or quarter resolution (`spray_info.z`): steps along the view ray to the scene depth, adds up the fog's
//                 density (height falloff x drifting 3D noise) and the light it sends to the camera;
//                 each step asks the sun's cascaded shadow map whether the sun reaches it, which is
//                 what makes the shafts. Output rgb = light added, a = how much of the scene is left.
//   fs_resolve    half resolution: blends the new march into last frame's result, found by
//                 re-projecting a point on the ray with last frame's camera and clamped to the new
//                 frame's 3x3 neighbourhood, so the per-frame jitter averages out without trails.
//   fs_composite  full resolution: depth-aware 4-tap upsample of the resolved target, blended over the
//                 frame as `scene * a + rgb` by the pipeline's blend state (One, SrcAlpha).
// Colours are raw gamma values, like every Classic world shader's output.

import bevy_core_pipeline::fullscreen_vertex_shader::FullscreenVertexOutput;
import bevy_render::view::View;
import bevy_pbr::render::mesh_view_types::Lights;
import bevy_pbr::render::mesh_view_types::DIRECTIONAL_LIGHT_FLAGS_SHADOWS_ENABLED_BIT;

struct FogMarchParams {
    // rgb fog body colour, a overall density (per yard at the base height)
    fog: vec4<f32>,
    // rgb sunlit colour of the fog, a shaft strength
    sun: vec4<f32>,
    // x base height (world y), y falloff per yard above it, z march range (yd), w noise amount 0..1
    shape: vec4<f32>,
    // xyz noise drift offset (noise units), w noise cells per yard
    drift: vec4<f32>,
    // x step count, y debug view (0 none, 1 depth, 2 sun visibility, 3 fog only), z forward-scatter g,
    // w ceiling above the base (yd): no fog over it
    march: vec4<f32>,
    // x frame jitter 0..1, y share of the fog body that needs no sun (ambient), z max opacity,
    // w share of the new frame in the temporal blend (1 = no history)
    misc: vec4<f32>,
    // Ground mist, a thin white layer lying at the base height: x density per yard at the base,
    // y falloff per yard above it, z noise cells per yard, w how broken it is (0 a sheet, 1 patches)
    mist: vec4<f32>,
    // rgb colour of the mist and spray body, a screen-space ambient occlusion strength (0 off; round 4)
    mist_color: vec4<f32>,
    // x number of spray volumes, y their density per yard at the centre, z the march target's divisor (2 or 4), w rain 0..1 (round 4)
    spray_info: vec4<f32>,
    // Spray volumes (waterfall feet): xyz centre, w radius (yd); half again as tall as wide
    spray: array<vec4<f32>, 4>,
    // Last frame's clip_from_world, to find where a fog sample was on screen then.
    prev_clip_from_world: mat4x4<f32>,
    // rgb colour of the lamp glow, a number of lamps
    lamp_color: vec4<f32>,
    // Lamps: xyz world position, w strength
    lamps: array<vec4<f32>, 16>,
    // Screen-space occlusion shape: x world radius (yd), y gain; z aerial haze extinction per yd, w its start distance (yd).
    ao_shape: vec4<f32>,
    // LAB_LIGHT2 aerial perspective: rgb the cool haze colour, a its strength (0 off).
    l2a: vec4<f32>,
    // LAB_LIGHT2 wet world: rgb the sky colour the wet ground mirrors, a wetness 0..1 (0 dry; also switches the finer rain streaks).
    l2b: vec4<f32>,
    // LAB_RAINFX2: x on (1) / off (0); y the linear HDR frame (1: decode the light added at the composite); zw spare.
    l2c: vec4<f32>,
}

@group(0) @binding(0) var<uniform> view: View;
@group(0) @binding(1) var<uniform> lights: Lights;
@group(0) @binding(2) var shadow_maps: texture_depth_2d_array;
@group(0) @binding(3) var shadow_sampler: sampler_comparison;
@if(MULTISAMPLED) @group(0) @binding(4) var scene_depth: texture_depth_multisampled_2d;
@if(!MULTISAMPLED) @group(0) @binding(4) var scene_depth: texture_depth_2d;
@group(0) @binding(5) var<uniform> params: FogMarchParams;
@group(0) @binding(6) var noise_tex: texture_3d<f32>;
@group(0) @binding(7) var noise_sampler: sampler;
@if(COMPOSITE) @group(0) @binding(8) var fog_tex: texture_2d<f32>;
@if(RESOLVE) @group(0) @binding(8) var raw_tex: texture_2d<f32>;
@if(RESOLVE) @group(0) @binding(9) var history_tex: texture_2d<f32>;
@if(RESOLVE) @group(0) @binding(10) var history_sampler: sampler;

fn load_depth(pixel: vec2<i32>) -> f32 {
    let size = vec2<i32>(textureDimensions(scene_depth));
    return textureLoad(scene_depth, clamp(pixel, vec2<i32>(0), size - vec2<i32>(1)), 0);
}

// World position of a full-resolution pixel centre at a reverse-z depth.
fn world_at(pixel: vec2<f32>, depth: f32) -> vec3<f32> {
    let uv = pixel / vec2<f32>(textureDimensions(scene_depth));
    let ndc = vec3<f32>(uv.x * 2.0 - 1.0, 1.0 - uv.y * 2.0, depth);
    let p = view.world_from_clip * vec4<f32>(ndc, 1.0);
    return p.xyz / p.w;
}

// The sun's visibility at a world point: 1 lit, 0 shadowed, 1 beyond the last cascade.
fn sun_visibility(light_id: u32, world: vec3<f32>, view_depth: f32) -> f32 {
    let light = &lights.directional_lights[light_id];
    var cascade_index = (*light).num_cascades;
    for (var i = 0u; i < (*light).num_cascades; i++) {
        if view_depth < (*light).cascades[i].far_bound {
            cascade_index = i;
            break;
        }
    }
    if cascade_index >= (*light).num_cascades {
        return 1.0;
    }
    let clip = (*light).cascades[cascade_index].clip_from_world * vec4<f32>(world, 1.0);
    if clip.w <= 0.0 {
        return 1.0;
    }
    let ndc = clip.xyz / clip.w;
    if any(abs(ndc.xy) > vec2<f32>(1.0)) || ndc.z < 0.0 || ndc.z > 1.0 {
        return 1.0;
    }
    let uv = ndc.xy * vec2<f32>(0.5, -0.5) + vec2<f32>(0.5);
    return textureSampleCompareLevel(
        shadow_maps,
        shadow_sampler,
        uv,
        i32((*light).depth_texture_base_index + cascade_index),
        ndc.z,
    );
}

// The first directional light that casts shadows, or the light count when none does.
fn shadow_sun() -> u32 {
    for (var i = 0u; i < lights.n_directional_lights; i++) {
        if (lights.directional_lights[i].flags & DIRECTIONAL_LIGHT_FLAGS_SHADOWS_ENABLED_BIT) != 0u {
            return i;
        }
    }
    return lights.n_directional_lights;
}

fn interleaved_noise(pixel: vec2<f32>) -> f32 {
    return fract(52.9829189 * fract(dot(pixel, vec2<f32>(0.06711056, 0.00583715))));
}

// The march target's divisor: one of its texels stands on every `scale`-th scene pixel.
fn target_scale() -> f32 {
    return max(params.spray_info.z, 1.0);
}

// Haze density per yard at a world point (the marched part of the fog).
fn density_at(world: vec3<f32>) -> f32 {
    let height = world.y - params.shape.x;
    if height > params.march.w {
        return 0.0;
    }
    let ceiling_fade = clamp((params.march.w - height) / max(params.march.w * 0.25, 1.0), 0.0, 1.0);
    let layer = exp(-max(height, -8.0) * params.shape.y);
    var shaped = 1.0;
    if params.shape.w > 0.0 {
        let p = world * params.drift.w + params.drift.xyz;
        let n = textureSampleLevel(noise_tex, noise_sampler, p, 0.0).r;
        // Banks: clear air between them, up to twice the even density inside.
        shaped = mix(1.0, smoothstep(0.35, 0.75, n) * 2.0, params.shape.w);
    }
    return params.fog.a * layer * shaped * ceiling_fade;
}

// Ground mist along a ray, in closed form: the layer's density is `mist.x * exp(-mist.y * height)`,
// which integrates along a straight ray without stepping. Two noise taps break it into patches.
// Returns the optical depth (x) and a point in the layer to ask the sun about (yzw).
fn mist_along(eye: vec3<f32>, ray: vec3<f32>, reach: f32) -> vec4<f32> {
    let k = params.mist.y;
    let h0 = max(eye.y - params.shape.x, 0.0);
    var length_in = reach;
    // A ray going down stops counting at the base height (the lake surface).
    if ray.y < -1e-4 {
        length_in = min(reach, h0 / -ray.y);
    }
    let slope = k * ray.y;
    var column = length_in;
    if abs(slope * length_in) > 1e-3 {
        column = (1.0 - exp(-slope * length_in)) / slope;
    }
    let even = params.mist.x * exp(-k * h0) * column;
    if even < 1e-3 {
        return vec4<f32>(0.0, eye);
    }
    // Where most of that mist lies: where the ray is within a layer depth of the base, or its far end.
    var t_mid = length_in * 0.7;
    if ray.y > 1e-4 {
        t_mid = min(length_in, 1.0 / slope) * 0.5;
    }
    let point = eye + ray * t_mid;
    let ground = vec3<f32>(point.x, params.shape.x * 2.5, point.z) * params.mist.z + params.drift.xyz * 1.7;
    let wide = textureSampleLevel(noise_tex, noise_sampler, ground * 0.31 + vec3<f32>(0.5, 0.2, 0.1), 0.0).r;
    let wisp = textureSampleLevel(noise_tex, noise_sampler, ground, 0.0).r;
    let n = wide * 0.65 + wisp * 0.35;
    let patches = mix(1.0, smoothstep(0.38, 0.62, n) * 1.8, params.mist.w);
    return vec4<f32>(even * patches, point);
}

// Spray volumes along a ray: each is an ellipsoid (half again as tall as wide), cut by the ray and
// sampled at three points inside the cut. Returns the optical depth.
fn spray_along(eye: vec3<f32>, ray: vec3<f32>, reach: f32) -> f32 {
    let squash = vec3<f32>(1.0, 0.66, 1.0);
    var depth = 0.0;
    let sprays = i32(params.spray_info.x);
    for (var i = 0; i < sprays; i++) {
        let volume = params.spray[i];
        let radius = max(volume.w, 1.0);
        let o = (eye - volume.xyz) * squash;
        let d = ray * squash;
        let a = dot(d, d);
        let half_b = dot(o, d);
        let c = dot(o, o) - radius * radius;
        let disc = half_b * half_b - a * c;
        if disc <= 0.0 {
            continue;
        }
        let root = sqrt(disc);
        let t_in = max((-half_b - root) / a, 0.0);
        let t_out = min((-half_b + root) / a, reach);
        if t_out <= t_in {
            continue;
        }
        let span = t_out - t_in;
        let middle = eye + ray * (t_in + span * 0.5);
        let billow = textureSampleLevel(noise_tex, noise_sampler, middle * 0.06 + vec3<f32>(0.0, -params.drift.x * 6.0, 0.0), 0.0).r;
        var sum = 0.0;
        for (var j = 0; j < 3; j++) {
            let q = (eye + ray * (t_in + span * (f32(j) + 0.5) / 3.0) - volume.xyz) * squash;
            let fall = max(1.0 - length(q) / radius, 0.0);
            sum += fall * fall;
        }
        depth += params.spray_info.y * (sum / 3.0) * span * (0.4 + 1.2 * billow);
    }
    return depth;
}

// Lamp glow in the fog along a ray, in closed form: a point light's 1/d^2 falloff integrates along a
// straight ray to an arctangent, so each lamp costs a few operations and no steps. The fog's density is
// taken at the lamp (haze plus ground mist). No shadowing: the ray stops at the scene, which hides
// lamps behind walls.
fn lamp_glow(eye: vec3<f32>, ray: vec3<f32>, reach: f32) -> vec3<f32> {
    var sum = 0.0;
    let lamps = i32(params.lamp_color.a);
    for (var i = 0; i < lamps; i++) {
        let lamp = params.lamps[i];
        if lamp.w <= 0.0 {
            continue;
        }
        let v = lamp.xyz - eye;
        let along = dot(v, ray);
        // Not closer than 0.7 yd: a lamp's own pixel does not burn out, and a quarter-size target holds it.
        let miss = sqrt(max(dot(v, v) - along * along, 0.49));
        let column = (atan((reach - along) / miss) - atan(-along / miss)) / miss;
        let height = lamp.y - params.shape.x;
        let air = params.fog.a * exp(-max(height, -8.0) * params.shape.y)
            + params.mist.x * exp(-params.mist.y * max(height, 0.0));
        sum += lamp.w * air * column;
    }
    return params.lamp_color.rgb * min(sum, 0.6);
}

fn phase(cos_theta: f32, g: f32) -> f32 {
    // Henyey-Greenstein, scaled so that side-on (cos 0) is 1 at g = 0.
    let g2 = g * g;
    return (1.0 - g2) / pow(max(1.0 + g2 - 2.0 * g * cos_theta, 1e-3), 1.5);
}

struct Marched {
    light: vec3<f32>,
    left: f32,
    lit: f32,
}

fn march(pixel: vec2<f32>, depth: f32) -> Marched {
    let eye = view.world_position;
    // Sky (reverse-z 0) has no position: march the full range along the pixel's ray.
    let far = world_at(pixel, max(depth, 1e-7));
    var ray = far - eye;
    let reach = length(ray);
    ray /= max(reach, 1e-4);
    let range = select(min(reach, params.shape.z), params.shape.z, depth <= 0.0);
    // The haze lies in a slab (8 yd under the base to the ceiling): spend the steps only on the part
    // of the ray inside it.
    var t_first = 0.0;
    var t_last = range;
    let low = params.shape.x - 8.0;
    let high = params.shape.x + params.march.w;
    if abs(ray.y) > 1e-4 {
        let ta = (low - eye.y) / ray.y;
        let tb = (high - eye.y) / ray.y;
        t_first = max(t_first, min(ta, tb));
        t_last = min(t_last, max(ta, tb));
    } else if eye.y < low || eye.y > high {
        t_last = 0.0;
    }
    let span = max(t_last - t_first, 0.0);
    let forward = normalize((view.world_from_clip * vec4<f32>(0.0, 0.0, 1.0, 1.0)).xyz
        / (view.world_from_clip * vec4<f32>(0.0, 0.0, 1.0, 1.0)).w - eye);

    let sun_id = shadow_sun();
    let has_sun = sun_id < lights.n_directional_lights;
    var to_sun = vec3<f32>(0.0, 1.0, 0.0);
    if has_sun {
        to_sun = lights.directional_lights[sun_id].direction_to_light;
    }
    // 0..1: 1 looking straight at the sun, so lit fog is never brighter than `sun.rgb`.
    let glow = phase(dot(ray, to_sun), params.march.z) / phase(1.0, params.march.z);

    let steps = max(i32(params.march.x), 1);
    let jitter = fract(interleaved_noise(pixel) + params.misc.x);
    var acc: Marched;
    acc.light = vec3<f32>(0.0);
    acc.left = 1.0;
    acc.lit = 0.0;
    let debug_sun = i32(params.march.y) == 2;
    let lit_gain = (1.0 - params.misc.y) * clamp(0.15 + params.sun.a * glow, 0.0, 1.0);
    var t0 = 0.0;
    for (var i = 0; i < steps; i++) {
        if span <= 0.0 || (acc.left < 0.03 && !debug_sun) {
            break;
        }
        // Steps grow with distance: most samples lie near the camera, where shafts are sharpest.
        let f1 = f32(i + 1) / f32(steps);
        let t1 = span * f1 * f1;
        let dt = t1 - t0;
        let world = eye + ray * (t_first + t0 + dt * jitter);
        t0 = t1;
        let sigma = density_at(world);
        // The shadow map is only asked where there is fog to light (or for the debug view).
        if sigma * dt < 1e-4 && !debug_sun {
            continue;
        }
        var visible = 1.0;
        if has_sun {
            visible = sun_visibility(sun_id, world, dot(world - eye, forward));
        }
        acc.lit += visible / f32(steps);
        let through = exp(-sigma * dt);
        acc.light += acc.left * (1.0 - through) * (params.fog.rgb * params.misc.y + params.sun.rgb * visible * lit_gain);
        acc.left *= through;
    }
    // Ground mist and spray, white: no stepping, one closed-form column each, laid behind the haze
    // (they lie low and far, the haze is everywhere).
    var white = spray_along(eye, ray, range);
    var ask = eye + ray * min(range, 60.0);
    if params.mist.x > 0.0 {
        let mist = mist_along(eye, ray, range);
        white += mist.x;
        if mist.x > 0.0 {
            ask = mist.yzw;
        }
    }
    if white > 1e-3 && acc.left > 0.03 {
        var visible = 1.0;
        if has_sun {
            visible = sun_visibility(sun_id, ask, dot(ask - eye, forward));
        }
        let through = exp(-white);
        // White vapour shows more of its own colour in shade than the haze does: it is lit by the
        // whole sky, and at 0.3 it read as a dark veil at the falls.
        let own = max(params.misc.y, 0.65);
        acc.light += acc.left * (1.0 - through) * (params.mist_color.rgb * own + params.sun.rgb * visible * lit_gain * (1.0 - own) / max(1.0 - params.misc.y, 1e-3));
        acc.left *= through;
    }
    if params.lamp_color.a > 0.0 {
        acc.light += lamp_glow(eye, ray, range);
    }
    // The fog never hides the scene completely.
    let floor_left = 1.0 - params.misc.z;
    if acc.left < floor_left {
        let scale = (1.0 - floor_left) / max(1.0 - acc.left, 1e-4);
        acc.light *= scale;
        acc.left = floor_left;
    }
    return acc;
}

// Screen-space ambient occlusion from the scene depth (round 4, contact grounding): the Classic lighting path has no ambient
// term of its own to occlude, so the occlusion is multiplied over the finished frame in the composite. Twelve taps on a spiral
// of about 1.4 yd world radius, a normal from the depth gradient, each tap counted by how far it rises above the surface
// plane and faded by its distance (so a far wall does not darken a near floor); stable spiral with a short contact radius near the camera.
@if(COMPOSITE) fn ao_at(pixel: vec2<i32>, depth: f32) -> f32 {
    if depth <= 0.0 || params.mist_color.a <= 0.0 {
        return 0.0;
    }
    let size = vec2<f32>(textureDimensions(scene_depth));
    let centre = vec2<f32>(pixel) + vec2<f32>(0.5);
    let p = world_at(centre, depth);
    let dist = length(p - view.world_position);
    let fade = 1.0 - smoothstep(60.0, 140.0, dist);
    if fade <= 0.0 {
        return 0.0;
    }
    // Normal from the closer horizontal and vertical neighbour (no smear over a silhouette).
    let dx0 = load_depth(pixel + vec2<i32>(-1, 0));
    let dx1 = load_depth(pixel + vec2<i32>(1, 0));
    let dy0 = load_depth(pixel + vec2<i32>(0, -1));
    let dy1 = load_depth(pixel + vec2<i32>(0, 1));
    let px = select(world_at(centre + vec2<f32>(1.0, 0.0), dx1), world_at(centre - vec2<f32>(1.0, 0.0), dx0), abs(dx0 - depth) < abs(dx1 - depth));
    let py = select(world_at(centre + vec2<f32>(0.0, 1.0), dy1), world_at(centre - vec2<f32>(0.0, 1.0), dy0), abs(dy0 - depth) < abs(dy1 - depth));
    let sx = select(1.0, -1.0, abs(dx0 - depth) < abs(dx1 - depth));
    let sy = select(1.0, -1.0, abs(dy0 - depth) < abs(dy1 - depth));
    var n = normalize(cross((px - p) * sx, (py - p) * sy));
    // Face the eye (the cross's sign depends on the winding and the screen's y flip).
    if dot(n, view.world_position - p) < 0.0 {
        n = -n;
    }
    // The composite has no temporal filter. Keep the sample pattern continuous across pixels
    // and fade out inside portrait range, where a distant shoulder can otherwise shade a cheek.
    let near_weight = smoothstep(1.2, 7.0, dist);
    let radius = params.ao_shape.x * mix(0.18, 0.72, near_weight);
    // World radius to pixels: clip_from_view[1][1] is the focal length over the half height.
    let px_per_yd = view.clip_from_view[1][1] * size.y * 0.5 / max(dist, 0.5);
    let r_px = clamp(radius * px_per_yd, 3.0, 56.0);
    var occ = 0.0;
    const TAPS: i32 = 12;
    for (var i = 0; i < TAPS; i++) {
        let f = (f32(i) + 0.5) / f32(TAPS);
        let ang = f32(i) * 2.399963;
        let rad = r_px * (0.15 + 0.85 * f);
        let tap = centre + vec2<f32>(cos(ang), sin(ang)) * rad;
        if any(tap < vec2<f32>(0.0)) || any(tap >= size) {
            continue;
        }
        let td = load_depth(vec2<i32>(floor(tap)));
        if td <= 0.0 {
            continue;
        }
        let v = world_at(floor(tap) + vec2<f32>(0.5), td) - p;
        let l = length(v);
        let rise = dot(n, v) / max(l, 1e-4) - 0.24; // sin of the angle above the surface, less a bias (fine foliage stays clear)
        let range = 1.0 - smoothstep(radius * 0.22, radius, l);
        occ += max(rise, 0.0) * range;
    }
    let amount = occ / f32(TAPS) * params.ao_shape.y;
    // Bound the loss of direct light even deep inside a clump of blades.
    return 0.52 * (1.0 - exp(-1.65 * amount)) * near_weight * fade * params.mist_color.a;
}

// The surface normal from the depth gradient, facing the eye (the same construction as `ao_at`).
@if(COMPOSITE) fn surf_normal(pixel: vec2<i32>, depth: f32) -> vec3<f32> {
    let centre = vec2<f32>(pixel) + vec2<f32>(0.5);
    let p = world_at(centre, depth);
    let dx0 = load_depth(pixel + vec2<i32>(-1, 0));
    let dx1 = load_depth(pixel + vec2<i32>(1, 0));
    let dy0 = load_depth(pixel + vec2<i32>(0, -1));
    let dy1 = load_depth(pixel + vec2<i32>(0, 1));
    let px = select(world_at(centre + vec2<f32>(1.0, 0.0), dx1), world_at(centre - vec2<f32>(1.0, 0.0), dx0), abs(dx0 - depth) < abs(dx1 - depth));
    let py = select(world_at(centre + vec2<f32>(0.0, 1.0), dy1), world_at(centre - vec2<f32>(0.0, 1.0), dy0), abs(dy0 - depth) < abs(dy1 - depth));
    let sx = select(1.0, -1.0, abs(dx0 - depth) < abs(dx1 - depth));
    let sy = select(1.0, -1.0, abs(dy0 - depth) < abs(dy1 - depth));
    var n = normalize(cross((px - p) * sx, (py - p) * sy));
    if dot(n, view.world_position - p) < 0.0 {
        n = -n;
    }
    return n;
}

// The particle pool handles nearby drops. Farther out, sample sparse rain
// on concentric cylinders. World azimuth keeps the rain steady when turning.
// A new seed per falling cell breaks up the old repeating vertical columns.
@if(COMPOSITE) fn rain_hash(p: vec2<i32>) -> f32 {
    var h = u32(p.x) * 374761393u + u32(p.y) * 668265263u;
    h = (h ^ (h >> 13u)) * 1274126177u;
    h = h ^ (h >> 16u);
    return f32(h) * (1.0 / 4294967295.0);
}

@if(COMPOSITE) fn rain_sheets(ray: vec3<f32>, dist: f32) -> f32 {
    let horizontal = length(ray.xz);
    if horizontal < 0.12 {
        return 0.0;
    }
    let focal = view.clip_from_view[1][1] * f32(textureDimensions(scene_depth).y) * 0.5;
    let seconds = params.drift.x * (70.0 / 0.9);
    let az = atan2(ray.z, ray.x) * 0.15915494;
    let slope = ray.y / horizontal;
    let gust = sin(seconds * 0.71) * 0.035;
    var sum = 0.0;
    for (var i = 0; i < 3; i++) {
        let radius = select(select(11.0, 24.0, i == 1), 48.0, i == 2);
        let reach = radius / horizontal;
        let vis = smoothstep(0.8 * reach, 1.25 * reach, dist);
        if vis <= 0.0 {
            continue;
        }
        let cols = select(select(432.0, 980.0, i == 1), 1760.0, i == 2);
        let speed = 14.0 + 1.9 * f32(i);
        let y = radius * slope;
        // Shear the cell grid along the fall direction. Integer columns
        // join at the azimuth seam. Each drop stays inside its own cell.
        let wind = 0.14 + 0.026 * f32(i);
        let u = fract(az + (slope * wind + gust) * 0.15915494) * cols;
        let v = (y + view.world_position.y + seconds * speed) / 1.45;
        let cell = vec2<i32>(floor(vec2<f32>(u, v)));
        let seed = rain_hash(cell);
        let offset = rain_hash(cell + vec2<i32>(37, 113));
        let strength = rain_hash(cell + vec2<i32>(257, 31));
        let h = mix(0.09, 0.29, seed);
        let along = (fract(v) - mix(0.19, 0.81, offset)) / h;
        let across = fract(u) - mix(0.21, 0.79, seed) - along * (offset - 0.5) * 0.13;
        let width = clamp(reach * cols / (6.2831853 * radius * focal), 0.035, 0.26);
        let profile = 1.0 - smoothstep(0.0, width, abs(across));
        let taper = smoothstep(-0.5, -0.28, along) * (1.0 - smoothstep(-0.28, 0.5, along));
        let gain = select(select(0.33, 0.18, i == 1), 0.085, i == 2);
        sum += vis * gain * profile * taper * smoothstep(0.26, 1.0, strength);
    }
    return sum * params.spray_info.w * smoothstep(0.12, 0.52, horizontal);
}

@if(MARCH) @fragment
fn fs_march(in: FullscreenVertexOutput) -> @location(0) vec4<f32> {
    // This target is 1/scale of the scene's size: its pixel (x, y) stands on scene pixel (x, y) * scale.
    let pixel = floor(in.position.xy) * target_scale();
    let depth = load_depth(vec2<i32>(pixel));
    let m = march(pixel + vec2<f32>(0.5), depth);
    let debug = i32(params.march.y);
    if debug == 2 {
        return vec4<f32>(vec3<f32>(m.lit), 0.0);
    }
    return vec4<f32>(m.light, m.left);
}

@if(COMPOSITE) @fragment
fn fs_composite(in: FullscreenVertexOutput) -> @location(0) vec4<f32> {
    let pixel = vec2<i32>(floor(in.position.xy));
    let depth = load_depth(pixel);
    let debug = i32(params.march.y);
    if debug == 1 {
        // Distance to the scene, 0..500 yd as black..white: proves the depth bind.
        let reach = length(world_at(vec2<f32>(pixel) + vec2<f32>(0.5), max(depth, 1e-7)) - view.world_position);
        return vec4<f32>(vec3<f32>(select(clamp(reach / 500.0, 0.0, 1.0), 1.0, depth <= 0.0)), 0.0);
    }
    // The four low-resolution texels around this pixel, each weighed by how close its own
    // scene depth is to this pixel's, so fog does not bleed across a silhouette.
    let half_size = vec2<i32>(textureDimensions(fog_tex));
    let scale = i32(target_scale());
    let at = vec2<f32>(pixel) / target_scale();
    let base = vec2<i32>(floor(at));
    let frac = at - floor(at);
    var sum = vec4<f32>(0.0);
    var weight = 0.0;
    for (var j = 0; j < 2; j++) {
        for (var i = 0; i < 2; i++) {
            let tap = clamp(base + vec2<i32>(i, j), vec2<i32>(0), half_size - vec2<i32>(1));
            let tap_depth = load_depth(tap * scale);
            let bilinear = mix(1.0 - frac.x, frac.x, f32(i)) * mix(1.0 - frac.y, frac.y, f32(j));
            // Reverse-z depth is near/distance: compare as a ratio.
            let ratio = min(depth, tap_depth) / max(max(depth, tap_depth), 1e-7);
            let alike = select(pow(ratio, 8.0), 1.0, depth <= 0.0 && tap_depth <= 0.0);
            let w = bilinear * alike + 1e-5;
            sum += textureLoad(fog_tex, tap, 0) * w;
            weight += w;
        }
    }
    var fog = sum / weight;
    // The linear HDR frame (l2c.y): every colour added here is a gamma colour; decode each one where it is added. The
    // march's own light is premultiplied by its cover (1 - a): decode the colour it stands for, then premultiply again.
    let lin_f = params.l2c.y > 0.5;
    if lin_f {
        let cover = 1.0 - fog.a;
        if cover > 1e-3 {
            // A blend toward bright fog in linear light reads far hazier than the same weight in gamma: cover^1.6 brings
            // a mid-grey scene under a pale veil back to the gamma blend's value (0.3 under 0.8 at 30%: 0.45 vs 0.43).
            let cover_l = pow(cover, 1.6);
            fog = vec4<f32>(fog_lin(min(max(fog.rgb, vec3<f32>(0.0)) / cover, vec3<f32>(4.0))) * cover_l, 1.0 - cover_l);
        }
    }
    // Contact occlusion over the finished frame: it darkens what the fog leaves of the scene.
    fog.a *= 1.0 - ao_at(pixel, depth);
    // LAB_LIGHT2: aerial perspective and the wet world, on solid surfaces (the sky is not touched).
    if depth > 0.0 && (params.l2a.a > 0.0 || params.l2b.a > 0.0) {
        let wp = world_at(vec2<f32>(pixel) + vec2<f32>(0.5), depth);
        let to_eye = view.world_position - wp;
        let reach_l2 = length(to_eye);
        if params.l2a.a > 0.0 {
            // Cool haze that grows with distance: scene * (1 - t) + haze * t, applied under the fog's own blend.
            let t_g = (1.0 - exp(-max(reach_l2 - params.ao_shape.w, 0.0) * params.ao_shape.z)) * params.l2a.a;
            let t = select(t_g, pow(t_g, 1.6), lin_f); // the same linear-blend correction as the march's cover
            fog = vec4<f32>(fog.rgb + fog_frame(params.l2a.rgb, lin_f) * (t * fog.a), fog.a * (1.0 - t));
        }
        let wet = params.l2b.a;
        if wet > 0.0 && reach_l2 < 260.0 {
            let n = surf_normal(pixel, depth);
            let up = smoothstep(0.55, 0.95, n.y);
            let v = to_eye / max(reach_l2, 1e-3);
            let fres = pow(1.0 - clamp(dot(n, v), 0.0, 1.0), 4.0);
            let near = 1.0 - smoothstep(120.0, 260.0, reach_l2);
            let fx2 = params.l2c.x > 0.5;
            // Puddles: low-frequency noise over flat ground, mirroring the sky.
            let pn = textureSampleLevel(noise_tex, noise_sampler, vec3<f32>(wp.x * 0.030, 0.37, wp.z * 0.030), 0.0).r * 0.65
                + textureSampleLevel(noise_tex, noise_sampler, vec3<f32>(wp.x * 0.11, 0.71, wp.z * 0.11), 0.0).r * 0.35;
            // Round 2 (LAB_RAINFX2): street cobbles count as flat (a little slope), more of them, crisp edges, and a broken edge from a finer octave.
            let flat_g = select(smoothstep(0.88, 0.97, n.y), smoothstep(0.80, 0.93, n.y), fx2);
            let pn2 = textureSampleLevel(noise_tex, noise_sampler, vec3<f32>(wp.x * 0.45, 0.13, wp.z * 0.45), 0.0).r;
            let pud_mask = select(smoothstep(0.50, 0.60, pn), smoothstep(0.53, 0.58, pn + (pn2 - 0.5) * 0.06), fx2);
            let pud = flat_g * pud_mask * smoothstep(0.35, 0.8, wet) * near;
            // Wet surfaces facing up (ground, roofs) go darker; a puddle darker still, and both pick up the sky at a grazing view.
            // Round 2: wet stone and timber walls go a little deeper too, so buildings hold their value against the sky.
            let wall = select(0.0, (1.0 - up) * 0.11 * smoothstep(0.2, 0.6, wet), fx2);
            let dark = (select(0.16, 0.20, fx2) * up + select(0.26, 0.34, fx2) * pud + wall) * wet * near;
            let fres_k = pow(1.0 - clamp(dot(n, v), 0.0, 1.0), select(4.0, 2.6, fx2));
            let refl = (select(0.06, 0.10, fx2) * up * fres_k * wet + pud * select(0.18 + 0.40 * fres, 0.16 + 0.30 * fres_k, fx2)) * near;
            var glow = vec3<f32>(0.0);
            // On the linear frame the lanterns are real point lights with real glints in the puddles (terrain.wesl): the painted
            // pools here, summed over every lamp in reach, flooded the whole lane yellow. Only the gamma frame keeps them.
            if fx2 && !lin_f {
                // Warm lantern light lying on wet ground: a pool under each lit lamp, a long streak down the puddles.
                let lamps = i32(params.lamp_color.a);
                for (var i = 0; i < lamps; i++) {
                    let lamp = params.lamps[i];
                    let d = wp.xz - lamp.xz;
                    let r = 2.4 + max(lamp.y - wp.y, 0.0) * 0.9;
                    let k = exp(-dot(d, d) / (r * r)) * lamp.w;
                    glow += fog_frame(params.lamp_color.rgb, lin_f) * k;
                }
                glow *= flat_g * (0.10 + 0.9 * pud) * wet * near * 0.55;
            }
            // (A gamma darkening `1 - dark` is its 2.4th power in linear light.)
            let keep = select(1.0 - dark, pow(max(1.0 - dark, 0.0), 2.4), lin_f);
            fog = vec4<f32>(fog.rgb + fog_frame(params.l2b.rgb, lin_f) * (refl * fog.a) + glow * fog.a, fog.a * keep);
        }
    }
    if params.spray_info.w > 0.0 {
        // A fixed nonzero depth also gives a finite ray for the sky.
        let centre = vec2<f32>(pixel) + vec2<f32>(0.5);
        let delta = world_at(centre, max(depth, 1e-6)) - view.world_position;
        let reach = select(length(delta), 1.0e5, depth <= 0.0);
        let sheet = rain_sheets(normalize(delta), reach);
        // Blend toward the local mist colour so drops against bright sky
        // do not turn into white lines. Keep more contrast on dark foliage.
        let opacity = clamp(sheet * 0.82, 0.0, 0.45);
        fog = vec4<f32>(mix(fog.rgb, fog_frame(params.mist_color.rgb, lin_f), opacity), fog.a * (1.0 - opacity));
    }
    if debug == 2 {
        return vec4<f32>(fog.rgb, 0.0);
    }
    if debug == 3 {
        return vec4<f32>(fog.rgb + vec3<f32>(0.5) * fog.a, 0.0);
    }
    return fog;
}

fn fog_lin(g: vec3<f32>) -> vec3<f32> {
    return select(pow((g + vec3<f32>(0.055)) / 1.055, vec3<f32>(2.4)), g / 12.92, g <= vec3<f32>(0.04045));
}

/// A gamma colour as the frame takes it: decoded on the linear HDR frame, as it is on the gamma one.
fn fog_frame(g: vec3<f32>, lin: bool) -> vec3<f32> {
    return select(g, fog_lin(max(g, vec3<f32>(0.0))), lin);
}

@if(RESOLVE) @fragment
fn fs_resolve(in: FullscreenVertexOutput) -> @location(0) vec4<f32> {
    let at = vec2<i32>(floor(in.position.xy));
    let size = vec2<i32>(textureDimensions(raw_tex));
    let raw = textureLoad(raw_tex, at, 0);
    if params.misc.w >= 1.0 {
        return raw;
    }
    // Where was this fog last frame? Fog has no one depth: take a point on the ray at the scene,
    // or 80 yd out where the scene is farther, which is where most of the visible fog lies.
    let scale = i32(target_scale());
    let pixel = vec2<f32>(at * scale) + vec2<f32>(0.5);
    let depth = load_depth(at * scale);
    let eye = view.world_position;
    var ray = world_at(pixel, max(depth, 1e-7)) - eye;
    let reach = length(ray);
    ray /= max(reach, 1e-4);
    let point = eye + ray * select(min(reach, 80.0), 80.0, depth <= 0.0);
    let before = params.prev_clip_from_world * vec4<f32>(point, 1.0);
    if before.w <= 0.0 {
        return raw;
    }
    let uv = before.xy / before.w * vec2<f32>(0.5, -0.5) + vec2<f32>(0.5);
    if any(uv < vec2<f32>(0.0)) || any(uv > vec2<f32>(1.0)) {
        return raw;
    }
    var lo = raw;
    var hi = raw;
    for (var j = -1; j <= 1; j++) {
        for (var i = -1; i <= 1; i++) {
            let near = textureLoad(raw_tex, clamp(at + vec2<i32>(i, j), vec2<i32>(0), size - vec2<i32>(1)), 0);
            lo = min(lo, near);
            hi = max(hi, near);
        }
    }
    let history = clamp(textureSampleLevel(history_tex, history_sampler, uv, 0.0), lo, hi);
    return mix(history, raw, params.misc.w);
}
