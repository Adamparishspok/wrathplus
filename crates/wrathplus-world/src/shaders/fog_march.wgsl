// Marched fog with sun shafts (`fog_march.rs`). Two entries:
//   fs_march      half resolution: steps along the view ray to the scene depth, adds up the fog's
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
    // x number of spray volumes, y their density per yard at the centre
    spray_info: vec4<f32>,
    // Spray volumes (waterfall feet): xyz centre, w radius (yd); half again as tall as wide
    spray: array<vec4<f32>, 4>,
    // Last frame's clip_from_world, to find where a fog sample was on screen then.
    prev_clip_from_world: mat4x4<f32>,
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

// Fog density per yard at a world point: x the haze (fog-coloured), y the mist and spray (white).
fn density_at(world: vec3<f32>) -> vec2<f32> {
    let height = world.y - params.shape.x;
    var haze = 0.0;
    if height <= params.march.w {
        let ceiling_fade = clamp((params.march.w - height) / max(params.march.w * 0.25, 1.0), 0.0, 1.0);
        let layer = exp(-max(height, -8.0) * params.shape.y);
        var shaped = 1.0;
        if params.shape.w > 0.0 {
            let p = world * params.drift.w + params.drift.xyz;
            let coarse = textureSampleLevel(noise_tex, noise_sampler, p, 0.0).r;
            let fine = textureSampleLevel(noise_tex, noise_sampler, p * 3.1 + vec3<f32>(0.37, 0.11, 0.73), 0.0).r;
            let n = coarse * 0.7 + fine * 0.3;
            // Banks: clear air between them, up to twice the even density inside.
            shaped = mix(1.0, smoothstep(0.35, 0.75, n) * 2.0, params.shape.w);
        }
        haze = params.fog.a * layer * shaped * ceiling_fade;
    }
    var white = 0.0;
    // Ground mist: only the few yards over the base are worth a noise sample.
    if params.mist.x > 0.0 && height * params.mist.y < 5.0 {
        let p = vec3<f32>(world.x, world.y * 2.5, world.z) * params.mist.z + params.drift.xyz * 1.7;
        let wide = textureSampleLevel(noise_tex, noise_sampler, p * 0.31 + vec3<f32>(0.5, 0.2, 0.1), 0.0).r;
        let wisp = textureSampleLevel(noise_tex, noise_sampler, p, 0.0).r;
        let n = wide * 0.65 + wisp * 0.35;
        let patches = mix(1.0, smoothstep(0.38, 0.62, n) * 1.8, params.mist.w);
        white += params.mist.x * exp(-max(height, 0.0) * params.mist.y) * patches;
    }
    let sprays = i32(params.spray_info.x);
    for (var i = 0; i < sprays; i++) {
        let volume = params.spray[i];
        let q = (world - volume.xyz) * vec3<f32>(1.0, 0.66, 1.0);
        let d = length(q) / max(volume.w, 1.0);
        if d < 1.0 {
            let billow = textureSampleLevel(noise_tex, noise_sampler, world * 0.06 + vec3<f32>(0.0, -params.drift.x * 6.0, 0.0), 0.0).r;
            let fall = 1.0 - d;
            white += params.spray_info.y * fall * fall * (0.4 + 1.2 * billow);
        }
    }
    return vec2<f32>(haze, white);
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
    var t0 = 0.0;
    for (var i = 0; i < steps; i++) {
        // Steps grow with distance: most samples lie near the camera, where shafts are sharpest.
        let f1 = f32(i + 1) / f32(steps);
        let t1 = range * f1 * f1;
        let dt = t1 - t0;
        let world = eye + ray * (t0 + dt * jitter);
        t0 = t1;
        let parts = density_at(world);
        let sigma = parts.x + parts.y;
        var visible = 1.0;
        if has_sun {
            visible = sun_visibility(sun_id, world, dot(world - eye, forward));
        }
        acc.lit += visible / f32(steps);
        if sigma <= 0.0 {
            continue;
        }
        let through = exp(-sigma * dt);
        let body = mix(params.fog.rgb, params.mist_color.rgb, parts.y / sigma) * params.misc.y;
        let sunlit = params.sun.rgb * visible * (1.0 - params.misc.y) * clamp(0.15 + params.sun.a * glow, 0.0, 1.0);
        acc.light += acc.left * (1.0 - through) * (body + sunlit);
        acc.left *= through;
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
    // This target is half the scene's size: its pixel (x, y) stands on scene pixel (2x, 2y).
    let pixel = floor(in.position.xy) * 2.0;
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
    // The four half-resolution texels around this pixel, each weighed by how close its own
    // scene depth is to this pixel's, so fog does not bleed across a silhouette.
    let half_size = vec2<i32>(textureDimensions(fog_tex));
    let at = (vec2<f32>(pixel) - vec2<f32>(0.5)) * 0.5;
    let base = vec2<i32>(floor(at));
    let frac = at - floor(at);
    var sum = vec4<f32>(0.0);
    var weight = 0.0;
    for (var j = 0; j < 2; j++) {
        for (var i = 0; i < 2; i++) {
            let tap = clamp(base + vec2<i32>(i, j), vec2<i32>(0), half_size - vec2<i32>(1));
            let tap_depth = load_depth(tap * 2);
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
    let pixel = vec2<f32>(at * 2) + vec2<f32>(0.5);
    let depth = load_depth(at * 2);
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
