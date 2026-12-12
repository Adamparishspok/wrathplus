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
    // Dev knobs (LAB_CLOUD_TUNE): x density, y shadow, z erosion, w tower roughness.
    tune: vec4<f32>,
    // Dev knobs (LAB_CLOUD_TUNE2, round 4): x mass frequency, y threshold offset (sparser sky), z base darkness, w alpha shoulder start.
    tune2: vec4<f32>,
}

@group(0) @binding(0) var<uniform> view: View;
@group(0) @binding(1) var<uniform> lights: Lights;
@group(0) @binding(2) var<uniform> globals: Globals;
@group(0) @binding(3) var<uniform> params: CloudMarchParams;
#ifdef MARCH
// A tileable 64^3 volume built once on the CPU (`cloud_march.rs`): r Perlin-Worley (the mass), g b a inverted
// Worley at 4, 8 and 16 cells (billows, cauliflower, wisps).
@group(0) @binding(4) var noise3: texture_3d<f32>;
@group(0) @binding(5) var noise_s: sampler;
#endif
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

// (cloud_march no longer uses cloud.wgsl's vol_dens: the density is the shape-volume model below.)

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
// Cumulus: a low-frequency coverage map (Perlin-Worley) shaped by a height profile (flat base, cauliflower top that
// rises where the coverage is deep), eroded by billow and wisp Worley from the volume, most at the top and at the
// thin edges. `lod` is the mip for the pixel's footprint (the deck is squashed near the horizon).
fn mass_freq() -> f32 { return params.tune2.x; } // round 4: 0.18 -> 0.40, masses 25 degrees wide like the references, not 60
const SLAB_K: f32 = 2.2;      // slab heights per deck unit, for the sun taps and the vertical texture axis

fn vol_sample(q: vec2<f32>, hn: f32, lod: f32) -> vec4<f32> {
    return textureSampleLevel(noise3, noise_s, vec3<f32>(q.x, hn * 0.45, q.y), lod);
}

// The mass: coverage ramp (wide, so edges feather) times the height profile. x density 0..1, y coverage, z billow.
fn mass_dens(q: vec2<f32>, hn: f32, thr: f32, lod: f32) -> vec3<f32> {
    // Two scales of weather: the mass field, and a slow bank field over it that opens clear gaps and merges banks.
    let bank = vol_sample(q * mass_freq() * 0.30, 0.5, lod).r;
    let m = vol_sample(q * mass_freq(), 0.0, lod).r + 0.52 * (bank - 0.5);
    let cov = smoothstep(thr, thr + 0.13, m); // 2026-12-12 round 3: +0.22 -> +0.13, defined edges ("blurry shapes") // was +0.30: a firmer edge, so the masses read as defined clouds
    let b = vol_sample(q * mass_freq() * 1.3, hn * 0.5, lod + 0.3).b;
    let tw = params.tune.w;
    // Tops rise where the mass is deep and vary lump to lump (towers and domes); bases hang in bumps.
    let top = (0.30 + 0.70 * cov) * (1.0 - tw * 0.50 * (1.0 - b));
    let b0 = tw * 0.12 * (1.0 - b) * cov;
    let bot = smoothstep(b0, b0 + 0.08, hn);
    let tf = 1.0 - smoothstep(top * 0.45, top, hn);
    return vec3<f32>(cov * bot * tf, cov, b);
}

fn cloud_dens(q: vec2<f32>, hn: f32, thr: f32, lod: f32, fine: bool) -> f32 {
    if hn < 0.0 || hn > 1.0 {
        return 0.0;
    }
    let ms = mass_dens(q, hn, thr, lod);
    var d = ms.x;
    if fine && d > 0.002 {
        // Billows (cauliflower), then wisps; erosion grows with height and toward the thin edge.
        let w = vol_sample(q * mass_freq() * 2.9, hn * 1.0, lod + 0.9).a;
        let det = ms.z * 0.58 + w * 0.42;
        let e = clamp(((0.22 + 0.66 * hn) * (1.0 - 0.35 * ms.y) + 0.12 * (1.0 - ms.y)) * params.tune.z, 0.0, 0.92); // 2026-12-12: more erosion toward the top, so tops are lumpy not domed
        d = clamp((d - (1.0 - det) * e) / (1.0 - e), 0.0, 1.0);
    }
    return d;
}

@fragment
fn fs_march(in: FullscreenVertexOutput) -> @location(0) vec4<f32> {
    let dir = view_ray(in.uv);
    // The deck coordinate and its screen-space footprint come first: derivatives need uniform control flow.
    let pd = dir.xz / (max(dir.y, 0.0) * 0.85 + 0.10) * 1.9;
    let fp = max(length(dpdx(pd)), length(dpdy(pd)));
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
    let thr = 0.60 - 0.42 * params.misc.x + params.tune2.y - 0.07 * params.misc.w; // LAB_LIGHT2: a little more cumulus, bigger masses
    let q0 = pd + drift * 0.6;
    // The mip for this pixel's footprint on the deck (a half-resolution pixel), for the lowest octave.
    let lod0 = clamp(log2(max(fp * mass_freq() * 64.0, 1e-4)), 0.0, 5.0);
    // Distance fade: far clouds thin into the haze instead of ending at a crisp line.
    let far = smoothstep(0.015, 0.20, dir.y);

    const STEPS: i32 = 14;
    let ln = normalize(l);
    let jit = fract(interleaved_noise(floor(in.position.xy)) + params.misc.y);
    let n_steps = f32(STEPS);
    // Phase: forward scatter toward the sun gives the silver lining on thin edges.
    let cos_t = max(dot(dir, ln), 0.0);
    let fwd = pow(cos_t, 6.0);
    var acc = 0.0;
    var light = 0.0;
    var od_total = 0.0;
    for (var i = 0; i < STEPS; i++) {
        let hn = (f32(i) + jit) / n_steps;
        let q = q0 * (1.0 + 0.03 * hn);
        let d = cloud_dens(q, hn, thr, lod0, true) * far;
        if d > 0.004 {
            // Three taps toward the sun, further apart each: the cloud's own shadow on this step.
            var od = 0.0;
            for (var j = 0; j < 3; j++) {
                let s = 0.07 * pow(2.6, f32(j));
                od += cloud_dens(q + ln.xz * s, hn + ln.y * s * SLAB_K, thr, lod0 + 0.5, j == 0) * (1.0 + f32(j) * 0.9);
            }
            let t_sun = exp(-od * 1.9 * params.tune.y) + 0.22 * exp(-od * 0.45 * params.tune.y);
            let a_i = 1.0 - exp(-d * 4.5 * params.tune.x / n_steps);
            // Sun through the cloud (a little of it scatters on even when shaded), silver lining toward the sun on
            // thin parts, an ambient sky term that grows with height (flatter, darker bases).
            let silver = fwd * (1.0 - smoothstep(0.0, 0.5, d)) * 0.6;
            let powder = 1.0 - 0.55 * exp(-d * 6.0);
            // Lit edges: a thin cloud edge (low density) turned to the sun takes a bright rim, so lumps have a lit side and a shaded base.
            let rim = (1.0 - smoothstep(0.0, 0.4, d)) * (0.15 + 0.5 * cos_t) * 0.5;
            let sun = t_sun * (0.86 + silver + rim) * mix(1.0, powder, 0.6);
            let amb = 0.03 + 0.28 * hn + 0.20 * (1.0 - smoothstep(0.02, 0.32, dir.y));
            // Round 4: a flat shaded base. The lowest slab takes little of the sun (it sits under the mass), the top takes it all.
            let up = mix(1.0 - params.tune2.z, 1.0, smoothstep(0.0, 0.55, hn));
            let rad = min(sun * 0.86 * up + amb * (0.6 + 0.4 * up), 1.2);
            light += (1.0 - acc) * a_i * rad;
            acc += (1.0 - acc) * a_i;
            od_total += d * 4.0 / n_steps;
        }
        if acc > 0.985 {
            break;
        }
    }
    // Second, higher layer (round 3): broken altocumulus, crisp cloudlets (a Worley cell core times a coverage field), not a
    // smeared haze. Flatter and smaller than the cumulus deck below it; the composite draws it white-ish behind.
    let pc = dir.xz / (dir.y * 0.55 + 0.08) * 3.2 + drift * 1.7 + vec2<f32>(5.0, 9.0);
    let thr2 = 0.64 - 0.26 * params.misc.x;
    let field = fbm(pc * 0.32 + vec2<f32>(2.0, 6.0), 4);
    let cells = 1.0 - smoothstep(0.18, 0.46, worley(pc * 1.15));
    let cirrus = smoothstep(thr2, thr2 + 0.05, field) * (0.25 + 0.75 * cells) * smoothstep(0.30, 0.42, 0.55 * field + 0.45 * cells) * 0.62 * (1.0 - acc) * far;
    // LAB_LIGHT2 (misc.w = 1): a low horizon bank layer of long flat strata, a different size from the cumulus above it, lit a
    // little more on the sun's side, so the sky has a near/far layering ("a clear horizon layer").
    var band = 0.0;
    if params.misc.w > 0.5 {
        let pb = dir.xz / (dir.y * 0.30 + 0.06) * 0.55 + drift * 1.3 + vec2<f32>(11.0, 3.0);
        let nb = fbm(vec2<f32>(pb.x * 0.55, pb.y * 1.5), 4);
        band = smoothstep(0.50, 0.68, nb) * (1.0 - smoothstep(0.10, 0.30, dir.y)) * smoothstep(0.015, 0.06, dir.y) * 0.85 * (1.0 - 0.3 * params.misc.x);
        light += (1.0 - acc) * band * (0.58 + 0.30 * cos_t);
        acc += (1.0 - acc) * band;
        od_total += band * 1.2;
    }
    // Round 4: contrast, not a saturating gain: the mean radiance maps 0.18..0.92 to 0..1, so a shaded base and a lit top differ clearly.
    let lit = smoothstep(0.18, 0.92, light / max(acc, 0.001));
    let thick = 1.0 - exp(-od_total * 0.55);
    // firmer cumulus alpha: a steeper shoulder so the rim is a defined edge and not a halo
    let acc_out = smoothstep(0.03 + params.tune2.w, 0.62, acc);
    return vec4<f32>(acc_out, lit, thick, cirrus);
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
