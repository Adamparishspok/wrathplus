// The volumetric cloud lane at half resolution (`cloud_march.rs`), for `cloud.wgsl` to sample. Two entries:
//   fs_march    half resolution: the same slab march as cloud.wgsl's in-shader lane (same density, same
//               constants), 12 steps from a start offset that moves every frame. Out: r opacity (acc),
//               g lit share (light / acc), b thickness, a the cirrus behind the cumulus.
//   fs_resolve  half resolution: blends the new march into last frame's result, found by re-projecting
//               the view ray (a point at infinity) with last frame's camera and clamped to the new
//               frame's 3x3 neighbourhood, so the moving offset averages out instead of leaving streaks.
// The clouds lie at infinity, so only the ray's direction matters: no depth, no camera position.

import bevy_core_pipeline::fullscreen_vertex_shader::FullscreenVertexOutput;
import bevy_render::view::View;
import bevy_render::globals::Globals;
import bevy_pbr::render::mesh_view_types::Lights;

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
    // Clouds rebuild (lit volumes), from `cloud_march.rs::v2_colours`, all linear: sun rgb light radiance (w 1 = lane on);
    // ldir xyz to the light, w night; amb_top rgb sky light from above, w storm; amb_bot rgb ground bounce, w authored
    // density; haze rgb horizon haze, w extinction per 1000 yd; knob x density, y cover bias, z powder, w silver.
    sun: vec4<f32>,
    ldir: vec4<f32>,
    amb_top: vec4<f32>,
    amb_bot: vec4<f32>,
    haze: vec4<f32>,
    knob: vec4<f32>,
    // Detail tiles (LAB_SKY_DETAIL): x on, y world yards per tile, z strength.
    detail: vec4<f32>,
}

@group(0) @binding(0) var<uniform> view: View;
@group(0) @binding(1) var<uniform> lights: Lights;
@group(0) @binding(2) var<uniform> globals: Globals;
@group(0) @binding(3) var<uniform> params: CloudMarchParams;
// A tileable 64^3 volume built once on the CPU (`cloud_march.rs`): r Perlin-Worley (the mass), g b a inverted
// Worley at 4, 8 and 16 cells (billows, cauliflower, wisps).
@if(MARCH) @group(0) @binding(4) var noise3: texture_3d<f32>;
@if(MARCH) @group(0) @binding(5) var noise_s: sampler;
// The 2D weather map (r cumulus coverage, g cumulus type, b altocumulus, a cirrus), tileable, same repeating sampler.
@if(MARCH) @group(0) @binding(6) var weather_tex: texture_2d<f32>;
@if(MARCH) @group(0) @binding(8) var detail_tex: texture_2d<f32>;
// The sky director's cloud actors (`sky_actors.rs`): row 0 [count, billow-frame origin xyz]; per actor two rows
// [centre xyz, bound] and [first puff row, puffs, base y, billow]; per puff [xyz, r]. All camera-relative, yards.
@if(MARCH) struct SkyActors {
    rows: array<vec4<f32>, 989>,
}
@if(MARCH) @group(0) @binding(7) var<uniform> sky: SkyActors;
@if(RESOLVE) @group(0) @binding(4) var raw_tex: texture_2d<f32>;
@if(RESOLVE) @group(0) @binding(5) var history_tex: texture_2d<f32>;
@if(RESOLVE) @group(0) @binding(6) var history_sampler: sampler;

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

// Cumulus: a low-frequency coverage map (Perlin-Worley) shaped by a height profile (flat base, cauliflower top that
// rises where the coverage is deep), eroded by billow and wisp Worley from the volume, most at the top and at the
// thin edges. `lod` is the mip for the pixel's footprint (the deck is squashed near the horizon).
@if(MARCH) fn mass_freq() -> f32 { return params.tune2.x; } // round 4: 0.18 -> 0.40, masses 25 degrees wide like the references, not 60
@if(MARCH) const SLAB_K: f32 = 2.2;      // slab heights per deck unit, for the sun taps and the vertical texture axis

@if(MARCH) fn vol_sample(q: vec2<f32>, hn: f32, lod: f32) -> vec4<f32> {
    return textureSampleLevel(noise3, noise_s, vec3<f32>(q.x, hn * 0.45, q.y), lod);
}

// The mass: coverage ramp (wide, so edges feather) times the height profile. x density 0..1, y coverage, z billow.
@if(MARCH) fn mass_dens(q: vec2<f32>, hn: f32, thr: f32, lod: f32) -> vec3<f32> {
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

@if(MARCH) fn cloud_dens(q: vec2<f32>, hn: f32, thr: f32, lod: f32, fine: bool) -> f32 {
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

// ---------------------------------------------------------------------------------------------------------------
// Clouds rebuild (2026-12-12): lit volumes. The old lane above stepped through the slab's HEIGHT at one deck point
// (a vertical column under a 2D coverage map, whatever the view ray), normalised its light by its opacity (so thin
// edges came out as bright as lit tops) and added rim terms: flat plates with pale outlines. This lane marches the
// view ray through a real layer of air (a spherical shell 1100 to 3000 yd up, so the deck curves to a horizon),
// samples a 3D density (weather-map coverage, a height profile with a flat base and rounded tops, 3D Perlin-Worley
// lumps eroded by Worley billows), marches toward the sun at each sample for its optical depth (Beer-Lambert with a
// three-octave multiple-scattering term and a mild powder term), scatters with a two-lobe phase (the silver lining
// is the forward lobe through thin cloud, so it fades with density, never a drawn rim), takes sky light from above
// and ground bounce from below by height, and fades into the horizon haze by its distance. Output: premultiplied
// linear radiance and alpha. Mid altocumulus and high cirrus are thin single-intersection layers behind it.

@if(MARCH) const V2_PLANET: f32 = 60000.0;  // yd: curvature, so the deck meets a horizon about 12 km out
@if(MARCH) const V2_BOT: f32 = 1100.0;      // cumulus base
@if(MARCH) const V2_TOP: f32 = 3000.0;      // tallest tower top
@if(MARCH) const V2_ALTO: f32 = 4300.0;
@if(MARCH) const V2_CIRRUS: f32 = 8500.0;
@if(MARCH) const V2_WEATHER_TILE: f32 = 42000.0; // yd per weather-map tile
@if(MARCH) const V2_BASE_TILE: f32 = 5200.0;     // yd per 3D shape-noise tile (lumps of about 1300 yd)
@if(MARCH) const V2_DETAIL_TILE: f32 = 1300.0;   // yd per billow-noise tile

@if(MARCH) fn remap(v: f32, lo: f32, hi: f32) -> f32 {
    return clamp((v - lo) / max(hi - lo, 1e-4), 0.0, 1.0);
}

// Distance along a unit ray from a point `h` above the surface (straight up = +y) to the sphere `r` above it.
@if(MARCH) fn shell_t(dir: vec3<f32>, h0: f32, r: f32) -> f32 {
    let o = vec3<f32>(0.0, V2_PLANET + h0, 0.0);
    let b = dot(o, dir);
    let c = dot(o, o) - (V2_PLANET + r) * (V2_PLANET + r);
    let disc = b * b - c;
    return -b + sqrt(max(disc, 0.0));
}

@if(MARCH) fn v2_wind() -> vec2<f32> {
    return vec2<f32>(7.0, 2.6) * globals.time;
}

// Cover fraction: the share of the weather map that carries cumulus. Fair weather about 0.40, closing with the weather.
@if(MARCH) fn v2_cover() -> f32 {
    return clamp(0.20 + 0.06 * params.amb_bot.w + params.knob.y + 0.75 * params.misc.x, 0.05, 1.0);
}

// Cumulus density at world xz `p` and height `h` (yd above the camera's ground), 0..1. `detail` adds the billow erosion.
@if(MARCH) fn cu_density(p: vec2<f32>, h: f32, lod: f32, detail: bool) -> f32 {
    let hf = (h - V2_BOT) / (V2_TOP - V2_BOT);
    if hf <= 0.0 || hf >= 1.0 {
        return 0.0;
    }
    let shear = vec2<f32>(220.0, 60.0) * hf; // tops lean downwind
    let pw = p + v2_wind() + shear;
    let w = textureSampleLevel(weather_tex, noise_s, pw / V2_WEATHER_TILE, 0.0);
    let f = v2_cover();
    // Coverage: a smooth ramp over the weather field, so a cloud's footprint fades over hundreds of yards.
    let c = smoothstep(1.0 - f, 1.0 - f + 0.16, w.r);
    if c <= 0.001 {
        return 0.0;
    }
    // Height profile: a flat base, tops that rise where the cloud is deep and with its type (fair heaps to towers),
    // rounded (the coverage narrows toward the top, so a tower ends in a dome, not a cut).
    let top = mix(0.28, 1.0, w.g * w.g) * mix(0.55, 1.0, c);
    let grad = smoothstep(0.0, 0.05, hf) * (1.0 - smoothstep(top * 0.50, top, hf));
    let c_h = c * (1.0 - 0.45 * smoothstep(0.25, 1.0, hf / max(top, 0.05)));
    let n = textureSampleLevel(noise3, noise_s, vec3<f32>(pw.x, h * 1.2, pw.y) / V2_BASE_TILE, lod).r;
    let base = 0.45 + 0.55 * n;
    var d = remap(base * grad, 1.0 - c_h, 1.0) * c_h;
    if detail && d > 0.0 {
        // Billows on top (inverted Worley lumps kept, the creases between eaten), wisps at the base.
        let dn3 = textureSampleLevel(noise3, noise_s, vec3<f32>(pw.x + 31.0 * h * 0.01, h, pw.y) / V2_DETAIL_TILE, lod + 0.5);
        let dn = dn3.g * 0.55 + dn3.b * 0.30 + dn3.a * 0.15;
        let m = mix(dn, 1.0 - dn, smoothstep(0.0, 0.25, hf));
        d = remap(d, m * 0.36, 1.0);
    }
    return d;
}

// Henyey-Greenstein, normalised so an isotropic scatter is 1.
@if(MARCH) fn hg(cos_t: f32, g: f32) -> f32 {
    let g2 = g * g;
    return (1.0 - g2) / pow(max(1.0 + g2 - 2.0 * g * cos_t, 1e-4), 1.5);
}

@if(MARCH) fn phase2(cos_t: f32, k: f32) -> f32 {
    // Forward lobe (silver lining) and a soft back lobe. `k` scales g for the multiple-scattering octaves.
    return mix(hg(cos_t, -0.15 * k), hg(cos_t, 0.60 * k), 0.45 * params.knob.w);
}

// The sun's light at a point with optical depth `tau` toward it: three octaves of multiple scattering (each deeper
// octave dimmer, less absorbed, less directional), so the inside of a cloud is lit softly instead of going black.
@if(MARCH) fn sun_scatter(tau: f32, cos_t: f32) -> f32 {
    var s = 0.0;
    var a = 1.0;
    var b = 1.0;
    var k = 1.0;
    for (var o = 0; o < 3; o++) {
        s += a * exp(-tau * b) * phase2(cos_t, k);
        a *= 0.50;
        b *= 0.40;
        k *= 0.50;
    }
    return s;
}

// A thin single-intersection layer (altocumulus or cirrus) at height `h`: premultiplied linear radiance, alpha.
@if(MARCH) fn thin_layer(dir: vec3<f32>, h: f32, cirrus: bool, ln: vec3<f32>, cos_t: f32) -> vec4<f32> {
    let t = shell_t(dir, 0.0, h);
    let p = view.world_position.xz + dir.xz * t + v2_wind() * select(1.5, 2.6, cirrus);
    let uv = p / V2_WEATHER_TILE;
    var dens = 0.0;
    var lit = 1.0;
    let cov = clamp(select(0.16, 0.30, cirrus) + 0.5 * params.misc.x, 0.0, 1.0);
    if cirrus {
        let w = textureSampleLevel(weather_tex, noise_s, uv * 0.7, 0.0).a;
        let fine = textureSampleLevel(noise3, noise_s, vec3<f32>(p.x * 0.6, 900.0, p.y * 2.2) / V2_BASE_TILE, 0.0).r;
        dens = smoothstep(0.70 - 0.3 * cov, 1.0, w) * (0.55 + 0.45 * fine) * 0.22;
    } else {
        let w = textureSampleLevel(weather_tex, noise_s, uv, 0.0).b;
        let n3 = textureSampleLevel(noise3, noise_s, vec3<f32>(p.x, 2000.0, p.y) / 2600.0, 0.0);
        let cell = n3.r * 0.6 + n3.b * 0.4;
        let a = smoothstep(1.0 - cov, 1.0 - cov + 0.35, w);
        dens = smoothstep(0.30, 0.95, a * (0.45 + 0.65 * cell)) * 0.55;
        // Self-shadow: the same field a little toward the sun.
        let ps = p + normalize(ln.xz + vec2<f32>(1e-4)) * 160.0;
        let ws = textureSampleLevel(weather_tex, noise_s, ps / V2_WEATHER_TILE, 0.0).b;
        let ns = textureSampleLevel(noise3, noise_s, vec3<f32>(ps.x, 2000.0, ps.y) / 2600.0, 0.0);
        let shadow = smoothstep(0.30, 0.95, smoothstep(1.0 - cov, 1.0 - cov + 0.35, ws) * (0.45 + 0.65 * (ns.r * 0.6 + ns.b * 0.4)));
        lit = 1.0 - 0.45 * shadow;
    }
    let alpha = clamp(dens, 0.0, 1.0);
    let sunl = params.sun.rgb * lit * mix(1.0, phase2(cos_t, 1.0), 0.7) * select(0.85, 0.75, cirrus);
    let col = sunl + params.amb_top.rgb * select(0.85, 0.95, cirrus);
    let f = 1.0 - exp(-t * params.haze.w * 0.0008);
    return vec4<f32>(mix(col, params.haze.rgb, f) * alpha, alpha);
}

@if(MARCH) fn march_v2(in: FullscreenVertexOutput, dir: vec3<f32>) -> vec4<f32> {
    let ln = normalize(params.ldir.xyz);
    let cos_t = dot(dir, ln);
    let t0 = shell_t(dir, 0.0, V2_BOT);
    let t1 = shell_t(dir, 0.0, V2_TOP);
    let len = t1 - t0;
    // More, shorter steps where the ray crosses the layer at a slant (low in the sky).
    let n_steps = i32(mix(28.0, 44.0, 1.0 - smoothstep(0.05, 0.6, dir.y)));
    let ds = len / f32(n_steps);
    let jit = fract(interleaved_noise(floor(in.position.xy)) + params.misc.y);
    // The shape noise's mip for this pixel's footprint: a half-resolution pixel at the layer's distance.
    let px_ang = 2.0 / (view.clip_from_view[1][1] * view.viewport.w * 0.5);
    let sigma = 0.03 * params.knob.x * (1.0 + 0.8 * params.amb_top.w);
    let storm = params.amb_top.w;
    let night = params.ldir.w;
    var tr = 1.0;
    var lum = vec3<f32>(0.0);
    var dsum = 0.0;
    var wsum = 0.0;
    let sun_rad = params.sun.rgb;
    for (var i = 0; i < n_steps; i++) {
        let t = t0 + (f32(i) + jit) * ds;
        let pos = dir * t;
        let h = length(pos + vec3<f32>(0.0, V2_PLANET, 0.0)) - V2_PLANET;
        let p = view.world_position.xz + pos.xz;
        let lod = clamp(log2(max(t * px_ang / (V2_BASE_TILE / 64.0), 1e-3)), 0.0, 4.0);
        let d = cu_density(p, h, lod, true);
        if d > 0.003 {
            // Light march toward the sun: six taps, each further, coarse density (no billows).
            var tau = 0.0;
            var s = 45.0;
            var prev = 0.0;
            for (var j = 0; j < 6; j++) {
                let st = s - prev;
                let q = p + ln.xz * s;
                let hq = h + ln.y * s;
                tau += cu_density(q, hq, lod + 1.0, j < 2) * st;
                prev = s;
                s *= 1.9;
            }
            tau *= sigma;
            let hf = clamp((h - V2_BOT) / (V2_TOP - V2_BOT), 0.0, 1.0);
            // Powder: a little darker where the light has only just entered (creases on the sun side read as form).
            let powder = mix(1.0, 1.0 - exp(-tau * 2.0 - d * 1.5), params.knob.z * (0.5 + 0.5 * (1.0 - max(cos_t, 0.0))));
            let sun_l = sun_rad * sun_scatter(tau, cos_t) * powder;
            // Sky light from above grows with height (the base sits under the mass), ground bounce from below.
            let amb = params.amb_top.rgb * mix(0.45, 1.0, smoothstep(0.0, 0.8, hf)) + params.amb_bot.rgb * (1.0 - hf) * 0.9;
            let src = sun_l + amb;
            let st = d * sigma;
            let a = 1.0 - exp(-st * ds);
            lum += tr * a * src;
            dsum += tr * a * t;
            wsum += tr * a;
            tr *= 1.0 - a;
            if tr < 0.01 {
                break;
            }
        }
    }
    let alpha = 1.0 - tr;
    // Aerial perspective: by the mean distance of what was seen, the cloud fades toward the horizon haze.
    let dist = dsum / max(wsum, 1e-4);
    let f = 1.0 - exp(-dist * params.haze.w * 0.001);
    var col = mix(lum, params.haze.rgb * alpha, f);
    // Rain: heavy bases (a slate grey under the deck).
    col *= 1.0 - 0.45 * storm;
    // Behind the cumulus, the altocumulus, then the cirrus.
    let alto = thin_layer(dir, V2_ALTO, false, ln, cos_t);
    let cir = thin_layer(dir, V2_CIRRUS, true, ln, cos_t) * (1.0 - 0.6 * storm);
    let back = alto + cir * (1.0 - alto.a);
    let rgb = col + tr * back.rgb;
    let a_out = 1.0 - tr * (1.0 - back.a);
    // The deck thins into the horizon instead of ending at a line.
    let fade = smoothstep(0.0, 0.035, dir.y);
    return vec4<f32>(rgb, a_out) * fade;
}

// ---------------------------------------------------------------------------------------------------------------
// Detail tile, triplanar on a cloud surface: height (0..1) and its gradient in world axes (per tile unit).
@if(MARCH) fn detail_tri(q: vec3<f32>, n: vec3<f32>, lod: f32) -> vec4<f32> {
    var w = pow(abs(n), vec3<f32>(4.0));
    w /= max(w.x + w.y + w.z, 1e-4);
    let s = 1.0 / params.detail.y;
    let eps = 1.0 / 256.0;
    var h = 0.0;
    var g = vec3<f32>(0.0);
    // X plane (z, y), Y plane (x, z), Z plane (x, y); offsets so the three planes never line up.
    var uvs = array<vec2<f32>, 3>(q.zy * s, q.xz * s + vec2<f32>(0.31, 0.17), q.xy * s + vec2<f32>(0.71, 0.53));
    for (var i = 0; i < 3; i++) {
        let wi = w[i];
        if wi < 0.02 {
            continue;
        }
        let uv = uvs[i];
        let h0 = textureSampleLevel(detail_tex, noise_s, uv, lod).r;
        let hu = textureSampleLevel(detail_tex, noise_s, uv + vec2<f32>(eps, 0.0), lod).r;
        let hv = textureSampleLevel(detail_tex, noise_s, uv + vec2<f32>(0.0, eps), lod).r;
        let du = (hu - h0) / eps;
        let dv = (hv - h0) / eps;
        h += h0 * wi;
        if i == 0 {
            g += vec3<f32>(0.0, dv, du) * wi;
        } else if i == 1 {
            g += vec3<f32>(du, 0.0, dv) * wi;
        } else {
            g += vec3<f32>(du, dv, 0.0) * wi;
        }
    }
    return vec4<f32>(g, h);
}

// Custom sky system, stage b: sculpted cloud actors. Each actor is a smooth union of oblate spheroids cut flat at its base and
// roughened by Worley billows, ray-traced as a surface (crisp, anti-aliased silhouette) and lit at runtime: a soft
// lit/shade ramp on the normal toward the sun, a soft self-shadow ray through the actor, sky light by how far the
// normal faces up, ground bounce on the underside, forward scatter at the silhouette toward the sun, and distance haze.

@if(MARCH) fn smin(a: f32, b: f32, k: f32) -> f32 {
    let h = max(k - abs(a - b), 0.0) / k;
    return min(a, b) - h * h * k * 0.25;
}

@if(MARCH) fn actor_sdf(a: i32, p: vec3<f32>) -> f32 {
    let r1 = sky.rows[2 + a * 2];
    let i0 = i32(r1.x);
    let n = i32(r1.y);
    var d = 1e9;
    for (var k = 0; k < n; k++) {
        let s = sky.rows[i0 + k];
        // Body puffs (negative radius) melt into one mass; lobes keep a seam.
        let r = abs(s.w);
        // Compress the lower deck into a shelf. Leave more vertical
        // room in the updrafts. Scale distance too for conservative steps.
        let aspect = select(0.86, 0.66, s.w < 0.0);
        let delta = p - s.xyz;
        let dist = length(vec3<f32>(delta.xz * aspect, delta.y)) - r * aspect;
        d = smin(d, dist, select(r * 0.34, r * 0.60, s.w < 0.0));
    }
    // A flat base, eased so the bottom edge is a soft rounded lip, not a knife.
    let cut = r1.z - p.y;
    let k = r1.w * 2.5;
    let h = max(k - abs(d - cut), 0.0) / k;
    return max(d, cut) + h * h * k * 0.25;
}

// Advect two scales of turbulent air through the moving envelope. Vertical flow
// lifts fine structure through the crown while shear pulls it away from the base.
@if(MARCH) fn billow(a: i32, p: vec3<f32>, lod: f32) -> f32 {
    let r = sky.rows[2 + a * 2];
    let q = (p + sky.rows[0].yzw) / r.w;
    let height = max(p.y - r.z, 0.0) / r.w;
    let flow = vec3<f32>(0.020, 0.055, 0.009) * globals.time;
    // Stretch the broad billows along the wind. Keep the smaller
    // eddies moving independently and filter them sooner in the distance.
    let drift = q - flow;
    let broad = textureSampleLevel(noise3, noise_s, drift * vec3<f32>(0.031, 0.054, 0.043), lod);
    let warp = (broad.rgb - vec3<f32>(0.5)) * 1.6;
    let fine = textureSampleLevel(noise3, noise_s,
        (q + warp - flow * 1.55 - vec3<f32>(0.22, 0.0, 0.08) * height) / 10.0, lod + 0.45);
    let body = dot(broad.rgb, vec3<f32>(0.48, 0.34, 0.18));
    let fringe = dot(fine.gba, vec3<f32>(0.54, 0.30, 0.16));
    let strength = mix(0.55, 1.0, smoothstep(0.0, 3.5, height));
    return r.w * strength * clamp(3.05 * (0.45 - body) + (0.54 - fringe), -1.2, 1.2);
}

@if(MARCH) fn actor_full(a: i32, p: vec3<f32>, lod: f32) -> f32 {
    let d = actor_sdf(a, p);
    if d > sky.rows[2 + a * 2].w * 1.6 {
        return d;
    }
    return d + billow(a, p, lod) * (1.0 - smoothstep(1.2, 1.6, d / sky.rows[2 + a * 2].w));
}

@if(MARCH) fn march_actors(in: FullscreenVertexOutput, dir: vec3<f32>, duv: f32) -> vec4<f32> {
    let ln = normalize(params.ldir.xyz);
    let cos_t = dot(dir, ln);
    let count = i32(sky.rows[0].x);
    // A half-resolution pixel's angle, for the hit tolerance and the anti-aliased edge.
    let px = 2.0 * duv / view.clip_from_view[1][1];
    var tr = 1.0;
    var lum = vec3<f32>(0.0);
    // C19: a clear night keeps about a tenth of the clouds, a little see-through (the stars are the subject); the rest fade out by dusk.
    let nt = params.ldir.w;
    let clear_n = nt * (1.0 - smoothstep(0.30, 0.70, params.amb_top.w));
    // The night sky behind the clouds (sky.wgsl's night floor, linear), so night bodies sit just under it.
    let ns = mix(vec3<f32>(0.012, 0.020, 0.052), vec3<f32>(0.090, 0.110, 0.195), exp(-max(dir.y, 0.0) * 7.0));
    let sky_lin = pow(ns, vec3<f32>(2.2));
    // How close (half-res pixels) this ray passed a nearer cloud's silhouette: a farther cloud just behind it is shaded
    // there, so overlapping masses separate (the daytime critique: weak shadow between masses).
    var front_px = 1e9;
    for (var a = 0; a < count; a++) {
        let c = sky.rows[1 + a * 2];
        let b = dot(dir, c.xyz);
        let disc = b * b - (dot(c.xyz, c.xyz) - c.w * c.w);
        if disc <= 0.0 || b + sqrt(disc) <= 0.0 {
            continue;
        }
        let sq = sqrt(disc);
        var t = max(b - sq, 0.0);
        let t_end = b + sq;
        var min_px = 1e9;
        var t_min = t;
        var hit = false;
        let lod = clamp(log2(max(t * px / (sky.rows[2 + a * 2].w * 22.0 / 64.0), 1e-3)), 0.0, 4.0);
        for (var i = 0; i < 48; i++) {
            let d = actor_full(a, dir * t, lod);
            let foot = px * t;
            if d / foot < min_px {
                min_px = d / foot;
                t_min = t;
            }
            if d < foot * 0.3 {
                hit = true;
                break;
            }
            t += max(d * 0.85, foot);
            if t > t_end {
                break;
            }
        }
        // Integrate the outer layer around the first crossing. Dense interiors
        // saturate quickly while grazing rays transmit the sky through wisps.
        let scale = sky.rows[2 + a * 2].w;
        let surface = select(t_min, t, hit);
        let feather = max(0.53 * scale, px * surface);
        if !hit && min_px * px * surface >= feather {
            continue;
        }
        var optical_depth = 0.0;
        for (var j = 0; j < 6; j++) {
            let along = surface + (f32(j) - 1.5) * feather * 0.85;
            let sd = actor_full(a, dir * along, lod);
            let density = 1.0 - smoothstep(-feather, feather, sd);
            optical_depth += density * density;
        }
        var alpha = 1.0 - exp(-1.65 * optical_depth);
        let thin = 1.0 - clear_n * smoothstep(0.08, 0.14, fract(c.w * 0.0731 + 0.29));
        alpha *= thin * (1.0 - 0.25 * clear_n);
        let behind = front_px;
        if thin > 0.5 {
            front_px = min(front_px, select(min_px, 0.0, hit));
        }
        if alpha <= 0.002 {
            continue;
        }
        // A ray that only grazes the cloud is shaded where it passed closest (where it stopped is past the cloud).
        if !hit {
            t = t_min;
        }
        let p = dir * t;
        let e = max(px * t * 0.8, max(4.0, scale * 0.17));
        var n = normalize(vec3<f32>(
            actor_full(a, p + vec3<f32>(e, 0.0, 0.0), lod) - actor_full(a, p - vec3<f32>(e, 0.0, 0.0), lod),
            actor_full(a, p + vec3<f32>(0.0, e, 0.0), lod) - actor_full(a, p - vec3<f32>(0.0, e, 0.0), lod),
            actor_full(a, p + vec3<f32>(0.0, 0.0, e), lod) - actor_full(a, p - vec3<f32>(0.0, 0.0, e), lod),
        ));
        // Detail tiles: secondary billows bend the normal and their creases darken (shape only; light stays runtime).
        var dh = 1.0;
        if params.detail.x > 0.5 {
            let dlod = clamp(log2(max(px * t * 1024.0 / params.detail.y, 1e-3)), 0.0, 9.0);
            let dt = detail_tri(p + sky.rows[0].yzw, n, dlod);
            let g = dt.xyz - n * dot(dt.xyz, n);
            n = normalize(n - g * 0.28 * params.detail.z);
            dh = clamp(mix(1.0, mix(0.30, 1.0, smoothstep(0.10, 0.70, dt.w)), params.detail.z), 0.15, 1.0);
        }
        // Soft self-shadow toward the light through this actor (no billows: they only add noise to it).
        var sh = 1.0;
        var st = sky.rows[2 + a * 2].w * 1.5;
        for (var j = 0; j < 7; j++) {
            let h = actor_sdf(a, p + ln * st);
            sh = min(sh, 5.0 * h / st);
            st += clamp(h, sky.rows[2 + a * 2].w, c.w * 0.4);
        }
        sh = clamp(sh, 0.0, 1.0);
        sh = sh * sh * (3.0 - 2.0 * sh);
        // Crevice occlusion: how open the space is just off the surface, so lobes separate with a shaded seam.
        // Two scales: the billow's own crease and the cloud's (a lobe tucked under or behind another goes dark).
        let ak = sky.rows[2 + a * 2].w * 5.0;
        let ak2 = c.w * 0.16;
        let ao = clamp(actor_sdf(a, p + n * ak) / ak, 0.0, 1.0) * mix(0.18, 1.0, clamp(actor_sdf(a, p + n * ak2) / ak2, 0.0, 1.0)) * dh;
        let ndl = dot(n, ln);
        // The lit/shade ramp: lit side, a soft terminator, shade side, as the references paint it.
        // Painted top light: whatever the sun's bearing, a heap's upper lobes catch light and its belly is shaded (every
        // reference cloud reads this way, back-lit or not); the sun ramp adds its side on top.
        let hb0 = clamp((p.y - sky.rows[2 + a * 2].z) / max(c.w, 1.0), 0.0, 1.0);
        // At night only the moon's side lights (C19: the top light drew pale rims on every night cloud).
        let top = smoothstep(0.05, 0.80, n.y) * mix(0.45, 1.0, sh) * smoothstep(0.18, 0.55, hb0) * (1.0 - 0.85 * nt);
        // The sun side as one broad mass: the ramp follows a normal blended toward the cloud's own centre-out
        // direction, so small billows shade a little and the big lit and shaded halves carry the form.
        let nb = normalize(mix(n, normalize(p - c.xyz), 0.24));
        let facing = dot(nb, ln);
        let bounce = smoothstep(0.10, 0.68, hb0) * smoothstep(-0.50, 0.50, facing) * (1.0 - nt);
        let ramp = max(smoothstep(-0.15, 0.60, facing) * mix(0.10, 1.0, sh), max(top * 0.55, bounce * 0.52)) * mix(0.20, 1.0, ao);
        let hb = clamp((p.y - sky.rows[2 + a * 2].z) / max(c.w, 1.0), 0.0, 1.0);
        let up = n.y * 0.5 + 0.5;
        // Shade: the sky light, most of the way to neutral (the references' shade is a soft blue-grey, not sky blue),
        // the underside warmed by ground bounce.
        let at = params.amb_top.rgb;
        let sky_n = mix(at, vec3<f32>(dot(at, vec3<f32>(0.2126, 0.7152, 0.0722))), 0.55) * 1.6;
        let lav = sky_n * vec3<f32>(1.0, 0.94, 1.06);
        let shade_col = mix(lav * 0.24 + params.amb_bot.rgb * 0.22, lav * 0.48, up) * mix(0.78, 1.0, hb) * mix(0.55, 1.0, ao);
        // At night the shade sits just under the night sky's own colour (soft shapes, never black holes in the stars).
        // C19: a little under the night sky, so a cloud is a soft dark shape that hides the stars, never a pale smoke.
        let body_n = sky_lin * mix(0.50, 0.80, up) * mix(0.75, 1.0, ao);
        let shade_n = mix(shade_col, body_n, nt);
        var col = shade_n + params.sun.rgb * ramp * 0.48 * params.knob.x * (1.0 - 0.55 * nt);
        // Forward scatter at the silhouette toward the sun: a lit fringe that fades with the angle from the sun.
        let fresnel = exp(-0.72 * optical_depth);
        col += params.sun.rgb * pow(max(cos_t, 0.0), 8.0) * fresnel * 0.35 * params.knob.w * (1.0 - smoothstep(0.0, 1.0, min_px)) * (1.0 - 0.9 * nt);
        // Moonlit silver (C19): the moon-facing edge of a cloud near the moon, none on the far side.
        let moon_side = pow(max(cos_t, 0.0), 2.0);
        col += params.sun.rgb * fresnel * smoothstep(-0.05, 0.6, dot(n, ln)) * (0.06 + 2.2 * moon_side) * nt;
        // Overlap shade: just behind a nearer cloud's silhouette this one is darker.
        col *= mix(0.62, 1.0, smoothstep(0.0, 9.0, behind));
        // Debug (`LAB_CLOUD2=,,,10` normals; `,,,20` ramp, shadow, occlusion as rgb).
        if params.knob.y > 15.0 {
            col = vec3<f32>(ramp, sh, ao);
        } else if params.knob.y > 5.0 {
            col = n * 0.5 + 0.5;
        }
        // The base thins out rather than ending in a hard rim: the lowest tenth of the heap is partly transparent.
        alpha *= mix(0.30, 1.0, smoothstep(0.0, 0.22, hb0));
        // Distance haze: far clouds sink into the horizon colour.
        let f = min(1.0 - exp(-t * params.haze.w * 0.0019), 0.45 + 0.4 * params.amb_top.w);
        col = mix(col, mix(params.haze.rgb, sky_lin, nt), f);
        col *= 1.0 - 0.45 * params.amb_top.w;
        alpha *= 1.0 - 0.35 * f;
        lum += tr * alpha * col;
        tr *= 1.0 - alpha;
        if tr < 0.01 {
            break;
        }
    }
    let cir = thin_layer(dir, V2_CIRRUS, true, ln, cos_t) * (1.0 - 0.6 * params.amb_top.w) * 0.5 * (1.0 - 0.8 * clear_n);
    // Composition: the references keep the zenith clear (from below a heap is only its flat base), so heaps thin out
    // above about 40 degrees.
    let zen = 1.0 - 0.85 * smoothstep(0.55, 0.85, dir.y);
    lum *= zen;
    tr = 1.0 - (1.0 - tr) * zen;
    let fade = smoothstep(0.0, 0.02, dir.y);
    return vec4<f32>(lum + tr * cir.rgb, 1.0 - tr * (1.0 - cir.a)) * fade;
}

// Project each layer onto a wind-driven ring. Integer cell counts and wrapped
// seeds keep the seam continuous through a full turn and across cell changes.
@if(MARCH) fn bank(dir: vec3<f32>, far_layer: bool, storm: f32, px: f32) -> vec4<f32> {
    let count = select(3.0, 6.0, far_layer);
    let speed = select(0.00034, 0.00014, far_layer);
    // Always centre the rings on the eye. Map coordinates can exceed
    // the ring radius and would stretch a bank across an entire hemisphere.
    let az = atan2(dir.z, dir.x) * 0.15915494;
    let t = globals.time;
    let arc = fract(az + t * speed + select(0.07, 0.19, far_layer)) * count;
    let cell = floor(arc);
    let seed = fract(cell * 0.618 + 0.27);
    let shelf = far_layer || cell == 2.0;
    let phase = t * 0.027 + seed * 19.0;
    let growth = 1.0 + 0.09 * sin(phase) + storm * 0.22;
    let base = select(0.016 + seed * 0.045, 0.06 + seed * 0.06, far_layer);
    let height = select(0.63 + 0.56 * seed, 0.58 + 0.28 * seed, far_layer) * growth;
    let v = select(0.88, 0.61, shelf) - (asin(clamp(dir.y, -1.0, 1.0)) - base) / height;
    let u = (fract(arc) - 0.5) * mix(1.032, 1.0, storm) + 0.5;
    let warp = textureSampleLevel(noise3, noise_s, vec3<f32>(u * 0.83, v * 0.63, seed + t * 0.003), 0.0).rg;
    let shear = (0.65 - v) * (0.055 + 0.07 * sin(phase * 0.7));
    let uv = vec2<f32>(select(u, 1.0 - u, seed > 0.55) + shear, v) + (warp - 0.5) * vec2<f32>(0.060, 0.048);
    let edge = min(uv, 1.0 - uv);
    let fade = smoothstep(0.0, 0.038, min(min(edge.x, edge.y), min(fract(arc), 1.0 - fract(arc))));
    let atlas = vec2<f32>(uv.x, (uv.y + select(0.0, 1.0, shelf)) * 0.5);
    let lod = clamp(log2(max(px * 1024.0 / height, 0.001)) - 1.4, 0.0, 4.0);
    let sample_rgba = textureSampleLevel(detail_tex, noise_s, atlas, lod) * fade;
    // The atlas is premultiplied. Use the original red channel to separate
    // warm lit ridges from blue shadows even on translucent edges.
    let sun_height = params.detail.z;
    let evening = params.detail.y;
    let low = 1.0 - smoothstep(0.035, 0.44, sun_height);
    let sunward = max(0.0, dot(dir, params.ldir.xyz));
    let lit = smoothstep(0.15, 0.86, sample_rgba.r / max(sample_rgba.a, 0.001));
    let dawn = vec3<f32>(1.10, 0.72, 0.64);
    let dusk = vec3<f32>(1.20, 0.48, 0.21);
    let gold = mix(dawn, dusk, evening) * (0.78 + 0.32 * sunward);
    let shade = mix(vec3<f32>(0.60, 0.67, 0.95), vec3<f32>(0.68, 0.43, 0.76), evening);
    let day = mix(vec3<f32>(1.0), vec3<f32>(1.08, 1.07, 1.03), lit);
    let light = mix(day, mix(shade, gold, lit), low * (1.0 - 0.65 * storm));
    // The highest ridges hold the last sunlight after the bases cool.
    let twilight = smoothstep(-0.075, 0.085, sun_height + 0.045 * lit);
    let rim = 0.24 * pow(sunward, 6.0) * (1.0 - sample_rgba.a);
    let colour = sample_rgba.rgb * light * mix(0.05, 1.0, twilight) + params.sun.rgb * rim * sample_rgba.a;
    let haze = select(0.035, 0.23, far_layer);
    let daylight = mix(colour, params.haze.rgb * sample_rgba.a, haze) * (1.0 - 0.64 * storm);

    // Keep the same silhouette across dusk. Recover the painted ridges as
    // a light mask, leaving the bases dark and the moon-facing edges silver.
    let night = 1.0 - smoothstep(-0.095, 0.025, sun_height);
    let moon = smoothstep(-0.04, 0.17, params.ldir.y) * night;
    let facing = pow(sunward, 4.0);
    let silver = lit * (0.045 + 0.18 * facing) + (1.0 - sample_rgba.a) * 0.32 * facing;
    let blue = mix(vec3<f32>(0.0012, 0.0020, 0.006), vec3<f32>(0.005, 0.009, 0.022), lit);
    let lunar = (blue + params.sun.rgb * moon * silver) * sample_rgba.a * (1.0 - 0.75 * storm);
    // Thin high wisps on clear nights so stars show between the denser banks.
    let opacity = 1.0 - night * (1.0 - storm) * select(0.19, 0.43, far_layer);
    return vec4<f32>(mix(daylight, lunar, night), sample_rgba.a) * opacity;
}

@if(MARCH) fn sky_banks(dir: vec3<f32>, duv: f32) -> vec4<f32> {
    let storm = clamp(params.amb_top.w, 0.0, 1.0);
    let px = 2.0 * duv / view.clip_from_view[1][1];
    let front = bank(dir, false, storm, px);
    let mid_ray = vec3<f32>(dir.z, dir.y - 0.115, -dir.x);
    let middle = bank(normalize(mid_ray), true, storm, px) * 0.84;
    let back = bank(dir, true, storm, px);
    let cirrus = thin_layer(dir, V2_CIRRUS, true, params.ldir.xyz, dot(dir, params.ldir.xyz));
    let cirrus_light = mix(0.08, 1.0, smoothstep(-0.09, 0.04, params.detail.z));
    let distant = back + (1.0 - back.a) * cirrus * cirrus_light;
    let clouds = front + (1.0 - front.a) * (middle + (1.0 - middle.a) * distant);
    // Deepen the clear upper sky, keeping the sun and horizon unobscured.
    let clear = smoothstep(0.04, 0.44, params.detail.z) * (1.0 - storm);
    let a = 0.78 * clear * smoothstep(0.04, 0.35, dir.y) * (1.0 - smoothstep(0.90, 0.995, dot(dir, params.ldir.xyz)));
    let blue = mix(vec3<f32>(0.22, 0.65, 1.0), vec3<f32>(0.004, 0.088, 0.53), smoothstep(0.10, 0.72, dir.y));
    return (clouds + (1.0 - clouds.a) * vec4<f32>(blue * a, a)) * smoothstep(0.0, 0.045, dir.y);
}

@if(MARCH) @fragment
fn fs_march(in: FullscreenVertexOutput) -> @location(0) vec4<f32> {
    let dir = view_ray(in.uv);
    // One march pixel's height in uv (any march resolution), taken while control flow is uniform.
    let duv = abs(dpdy(in.uv.y));
    // The deck coordinate and its screen-space footprint come first: derivatives need uniform control flow.
    let pd = dir.xz / (max(dir.y, 0.0) * 0.85 + 0.10) * 1.9;
    let fp = max(length(dpdx(pd)), length(dpdy(pd)));
    // Below the horizon the dome fades to nothing, and the planar projection divides by ~0 there:
    // a NaN would live on in the history.
    if dir.y <= 0.0 {
        return vec4<f32>(0.0);
    }
    if params.sun.w > 1.5 {
        if params.detail.w > 0.5 {
            return sky_banks(dir, duv);
        }
        return march_actors(in, dir, duv);
    }
    if params.sun.w > 0.5 {
        return march_v2(in, dir);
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

@if(RESOLVE) @fragment
fn fs_resolve(in: FullscreenVertexOutput) -> @location(0) vec4<f32> {
    let at = vec2<i32>(floor(in.position.xy));
    let size = vec2<i32>(textureDimensions(raw_tex));
    let raw = textureLoad(raw_tex, at, 0);
    if params.misc.z >= 1.0 || params.detail.w > 0.5 {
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
