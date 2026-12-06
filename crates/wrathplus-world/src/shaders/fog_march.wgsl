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

#import bevy_core_pipeline::fullscreen_vertex_shader::FullscreenVertexOutput
#import bevy_render::view::View
#import bevy_pbr::mesh_view_types::{Lights, DIRECTIONAL_LIGHT_FLAGS_SHADOWS_ENABLED_BIT}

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
    // rgb colour of the mist and spray body, a unused
    mist_color: vec4<f32>,
    // x number of spray volumes, y their density per yard at the centre, z the march target's divisor (2 or 4)
    spray_info: vec4<f32>,
    // Spray volumes (waterfall feet): xyz centre, w radius (yd); half again as tall as wide
    spray: array<vec4<f32>, 4>,
    // Last frame's clip_from_world, to find where a fog sample was on screen then.
    prev_clip_from_world: mat4x4<f32>,
    // rgb colour of the lamp glow, a number of lamps
    lamp_color: vec4<f32>,
    // Lamps: xyz world position, w strength
    lamps: array<vec4<f32>, 16>,
}

@group(0) @binding(0) var<uniform> view: View;
@group(0) @binding(1) var<uniform> lights: Lights;
@group(0) @binding(2) var shadow_maps: texture_depth_2d_array;
@group(0) @binding(3) var shadow_sampler: sampler_comparison;
#ifdef MULTISAMPLED
@group(0) @binding(4) var scene_depth: texture_depth_multisampled_2d;
#else
@group(0) @binding(4) var scene_depth: texture_depth_2d;
#endif
@group(0) @binding(5) var<uniform> params: FogMarchParams;
@group(0) @binding(6) var noise_tex: texture_3d<f32>;
@group(0) @binding(7) var noise_sampler: sampler;
#ifdef COMPOSITE
@group(0) @binding(8) var fog_tex: texture_2d<f32>;
#endif
#ifdef RESOLVE
@group(0) @binding(8) var raw_tex: texture_2d<f32>;
@group(0) @binding(9) var history_tex: texture_2d<f32>;
@group(0) @binding(10) var history_sampler: sampler;
#endif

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

#ifdef MARCH
@fragment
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
#endif

#ifdef COMPOSITE
@fragment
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
    let fog = sum / weight;
    if debug == 2 {
        return vec4<f32>(fog.rgb, 0.0);
    }
    if debug == 3 {
        return vec4<f32>(fog.rgb + vec3<f32>(0.5) * fog.a, 0.0);
    }
    return fog;
}
#endif

#ifdef RESOLVE
@fragment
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
#endif
