// The volumetric cloud lane at half resolution (`cloud_march.rs`), for `cloud.wgsl` to sample. Two entries:
//   fs_march    half resolution: the same slab march as cloud.wgsl's in-shader lane (same density, same
//               constants), 12 steps from a start offset that moves every frame. Out: r opacity (acc),
//               g lit share (light / acc), b thickness, a the cirrus behind the cumulus.
//   fs_resolve  half resolution: blends the new march into last frame's result, found by re-projecting
//               the view ray (a point at infinity) with last frame's camera and clamped to the new
//               frame's 3x3 neighbourhood, so the moving offset averages out instead of leaving streaks.
// The clouds lie at infinity, so only the ray's direction matters: no depth, no camera position.

#import bevy_core_pipeline::fullscreen_vertex_shader::FullscreenVertexOutput
#import bevy_render::view::View
#import bevy_render::globals::Globals
#import bevy_pbr::mesh_view_types::Lights

struct CloudMarchParams {
    // x cloud cover (the dome's max of cover and storm), y frame offset 0..1,
    // z share of the new frame in the temporal blend (1 = no history), w unused
    misc: vec4<f32>,
    // Last frame's clip_from_world, to find where a ray was on screen then.
    prev_clip_from_world: mat4x4<f32>,
}

@group(0) @binding(0) var<uniform> view: View;
@group(0) @binding(1) var<uniform> lights: Lights;
@group(0) @binding(2) var<uniform> globals: Globals;
@group(0) @binding(3) var<uniform> params: CloudMarchParams;
#ifdef RESOLVE
@group(0) @binding(4) var raw_tex: texture_2d<f32>;
@group(0) @binding(5) var history_tex: texture_2d<f32>;
@group(0) @binding(6) var history_sampler: sampler;
#endif

// --- copied from cloud.wgsl: keep in step ---

fn hash2(p: vec2<i32>) -> f32 {
    var h = u32(p.x) * 374761393u + u32(p.y) * 668265263u;
    h = (h ^ (h >> 13u)) * 1274126177u;
    h = h ^ (h >> 16u);
    return f32(h) * (1.0 / 4294967295.0);
}

fn vnoise(p: vec2<f32>) -> f32 {
    let i = vec2<i32>(floor(p));
    let f = fract(p);
    let u = f * f * f * (f * (f * 6.0 - 15.0) + 10.0);
    return mix(
        mix(hash2(i), hash2(i + vec2<i32>(1, 0)), u.x),
        mix(hash2(i + vec2<i32>(0, 1)), hash2(i + vec2<i32>(1, 1)), u.x),
        u.y,
    );
}

fn fbm(p_in: vec2<f32>, octaves: i32) -> f32 {
    var p = p_in;
    var a = 0.5;
    var s = 0.0;
    var norm = 0.0;
    for (var i = 0; i < octaves; i++) {
        s += a * vnoise(p);
        norm += a;
        p = vec2<f32>(p.x * 1.6 + p.y * 1.2, p.y * 1.6 - p.x * 1.2) + vec2<f32>(7.3, 3.1);
        a *= 0.5;
    }
    return s / norm;
}

fn worley(p: vec2<f32>) -> f32 {
    let c = vec2<i32>(floor(p));
    let f = fract(p);
    var m = 1.0;
    for (var y = -1; y <= 1; y++) {
        for (var x = -1; x <= 1; x++) {
            let o = vec2<i32>(x, y);
            let pt = vec2<f32>(hash2(c + o), hash2(c + o + vec2<i32>(57, 113)));
            let d = vec2<f32>(o) + pt - f;
            m = min(m, dot(d, d));
        }
    }
    return sqrt(m);
}

fn vol_dens(q: vec2<f32>, hn: f32, thr: f32, oct: i32) -> f32 {
    if hn < 0.0 || hn > 1.0 {
        return 0.0;
    }
    // A domain warp: value noise on a lattice makes facets; bending the lookup turns them into billows.
    let wq = q * 0.7;
    let qw = q + (vec2<f32>(vnoise(wq + vec2<f32>(5.1, 9.7)), vnoise(wq + vec2<f32>(2.3, 4.4))) - 0.5) * 1.1;
    let n = fbm(qw, oct);
    // Weather: a slow coverage field, so some regions carry big banks that reach the slab's top and others stay
    // small or open. Flat base, rounded tops (a squared rise, not a cone), edges feathered over a wide band.
    let cov = fbm(q * 0.21 + vec2<f32>(31.0, 17.0), 2);
    let t = thr + 0.02 + (0.5 - cov) * 0.30 + 0.17 * hn * hn;
    // 2026-12-10: the step was 0.045 wide and the lumps below were min-distance creases: stepped, spiky, cone-shaped
    // silhouettes. The edge now ramps over 0.20 and the lumps are smoothed.
    var d = smoothstep(t, t + 0.20, n) * smoothstep(0.0, 0.12, hn);
    if d > 0.0 && d < 0.999 && oct > 3 {
        let w = worley(q * 4.0 + vec2<f32>(hn * 1.5, 0.0)) * 0.7 + worley(q * 9.0 + vec2<f32>(3.1, hn * 2.0)) * 0.3;
        d = clamp(d - (1.0 - d) * smoothstep(0.1, 1.0, w) * (0.30 + 0.45 * hn), 0.0, 1.0);
    }
    return d;
}

// --- end of the copy ---

fn interleaved_noise(pixel: vec2<f32>) -> f32 {
    return fract(52.9829189 * fract(dot(pixel, vec2<f32>(0.06711056, 0.00583715))));
}

// The world-space view ray through a point of the view (uv 0..1, top left 0): the near-plane point
// (reverse-z 1) minus the eye.
fn view_ray(uv: vec2<f32>) -> vec3<f32> {
    let ndc = vec2<f32>(uv.x * 2.0 - 1.0, 1.0 - uv.y * 2.0);
    // In view space, then turned to world: a near-plane point in world space minus the camera position loses the
    // ray to float precision at world coordinates in the thousands (blocky clouds, build 37's first frames).
    let v = view.view_from_clip * vec4<f32>(ndc, 1.0, 1.0);
    let w = view.world_from_view;
    return normalize(mat3x3<f32>(w[0].xyz, w[1].xyz, w[2].xyz) * (v.xyz / v.w));
}

#ifdef MARCH
@fragment
fn fs_march(in: FullscreenVertexOutput) -> @location(0) vec4<f32> {
    let dir = view_ray(in.uv);
    // Below the horizon the dome fades to nothing, and the planar projection divides by ~0 there:
    // a NaN would live on in the history.
    if dir.y <= 0.0 {
        return vec4<f32>(0.0);
    }
    var l = vec3<f32>(0.3, 0.8, 0.3);
    if lights.n_directional_lights > 0u {
        l = lights.directional_lights[0].direction_to_light;
    }
    let drift = vec2<f32>(0.010, 0.004) * globals.time;
    let p = dir.xz / (dir.y * 0.85 + 0.10) * 1.9 + drift;
    // The dome's painted threshold without the kernel texel's 0.035 nudge (the march has no kernel tile).
    let thr = 0.555 - 0.36 * params.misc.x;

    // Fixed count: the temporal blend supplies the rest.
    const STEPS: i32 = 12;
    const SLAB: f32 = 0.26; // slab thickness as a share of the base height
    let pd = dir.xz / (dir.y * 0.85 + 0.10) * 1.9 * 2.4; // a higher deck: more, smaller clouds
    let ln = normalize(l);
    let dq = ln.xz * 1.9 * 2.4 * 0.085;
    let dh = ln.y * 0.085 / SLAB;
    // A new start offset each frame (golden-ratio walk on top of the per-pixel pattern).
    let jit = fract(interleaved_noise(floor(in.position.xy)) + params.misc.y);
    let n_steps = f32(STEPS);
    var acc = 0.0;
    var light = 0.0;
    var od_total = 0.0;
    for (var i = 0; i < STEPS; i++) {
        let hn = (f32(i) + jit) / n_steps;
        let q = pd * (1.0 + 0.04 * hn) + drift * 2.4;
        let d = vol_dens(q, hn, thr, 5);
        if d > 0.01 {
            var od = 0.0;
            for (var j = 1; j <= 3; j++) {
                od += vol_dens(q + dq * f32(j), hn + dh * f32(j), thr, 3);
            }
            let t_sun = exp(-od * 2.0);
            let a_i = 1.0 - exp(-d * 16.0 / n_steps);
            // Bases sit in the cloud's own shade; tops take the sun and the sky.
            light += (1.0 - acc) * a_i * (t_sun * 0.86 + 0.16 * hn + 0.05) * (0.60 + 0.40 * smoothstep(0.0, 0.5, hn));
            acc += (1.0 - acc) * a_i;
            od_total += d * 8.0 / n_steps;
        }
        if acc > 0.97 {
            break;
        }
    }
    let cirrus = smoothstep(thr + 0.08, thr + 0.34, fbm(vec2<f32>(p.x * 0.8 + p.y * 0.15, p.y * 1.25) + (vec2<f32>(fbm(p * 0.35 + vec2<f32>(3.0, 7.0), 3), fbm(p * 0.35 + vec2<f32>(9.0, 1.0), 3)) - 0.5) * 1.6 + vec2<f32>(11.0, 4.0), 5)) * 0.24 * (1.0 - acc);
    let lit = clamp(light / max(acc, 0.001), 0.0, 1.0);
    let thick = 1.0 - exp(-od_total * 0.55);
    return vec4<f32>(acc, lit, thick, cirrus);
}
#endif

#ifdef RESOLVE
@fragment
fn fs_resolve(in: FullscreenVertexOutput) -> @location(0) vec4<f32> {
    let at = vec2<i32>(floor(in.position.xy));
    let size = vec2<i32>(textureDimensions(raw_tex));
    let raw = textureLoad(raw_tex, at, 0);
    if params.misc.z >= 1.0 {
        return raw;
    }
    // A point at infinity (w = 0): the camera's move drops out, only its turn moves the clouds.
    let dir = view_ray(in.uv);
    let before = params.prev_clip_from_world * vec4<f32>(dir, 0.0);
    if before.w <= 1e-6 {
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
    return mix(history, raw, params.misc.z);
}
#endif
