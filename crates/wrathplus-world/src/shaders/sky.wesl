// The sky-dome gradient (`SkyExt`): the five Light.dbc SkyColor stops at the reference's ring
// elevations, then the fog colour at and below the horizon (`0x6d0d10`, `0x6d0f50`), interpolated
// per fragment by elevation. Depth is the far pin in `sky_vertex.wgsl`; this writes colour only.

import bevy_pbr::render::forward_io::VertexOutput;
import bevy_pbr::render::mesh_view_bindings::view;
import bevy_pbr::render::mesh_view_bindings::globals;

struct SkyColors {
    sky0: vec4<f32>, // zenith (90°)
    sky1: vec4<f32>, // 16.8°
    sky2: vec4<f32>, // 9.8°
    sky3: vec4<f32>, // 3.7°
    sky4: vec4<f32>, // 1.8°
    fog: vec4<f32>,  // horizon (0°) and below: LightIntBand row 7
    warp: vec4<f32>, // x = dawn/dusk warp strength S (0 = off), y = sun azimuth (rad), z = linear-HDR lane, w = night fx (0 off, else 1 + meteor rate)
    // The painted lane (`PaintedSky`), all zero when off.
    sun: vec4<f32>,     // xyz camera to sun, w = 1 painted on
    moon: vec4<f32>,    // xyz camera to moon, w = phase 0 new .. 0.5 full
    tint: vec4<f32>,    // rgb celestial colour (sRGB), w = star alpha
    weather: vec4<f32>, // x storm blend, y cloud cover, z lightning flash, w sun disc scale
    extra: vec4<f32>,   // x star rotation (rad), y aurora strength
};
@group(constants::MATERIAL_BIND_GROUP) @binding(100) var<uniform> sky: SkyColors;

// Glow `g` for a sun-relative azimuth phase, sampled linearly like `0x6d0f50` from the reference's
// six-keyframe wrap-around table at `0xce9af8` (written by `0x6ce210`); 0.125 is the sun bearing.
fn azimuth_glow(phase: f32) -> f32 {
    let p = fract(phase);
    if (p < 0.125) { return mix(0.0, 1.0, (p + 0.125) / 0.25); } // wrap 0.875(g0)→1.125(g1)
    else if (p < 0.375) { return mix(1.0, 0.0, (p - 0.125) / 0.25); }
    else if (p < 0.5) { return mix(0.0, -0.5, (p - 0.375) / 0.125); }
    else if (p < 0.625) { return mix(-0.5, -0.7, (p - 0.5) / 0.125); }
    else if (p < 0.75) { return mix(-0.7, -0.5, (p - 0.625) / 0.125); }
    else if (p < 0.875) { return mix(-0.5, 0.0, (p - 0.75) / 0.125); }
    else { return mix(0.0, 1.0, (p - 0.875) / 0.25); } // wrap 0.875(g0)→1.125(g1)
}

// One mid-ring's warped colour for glow `g` (`0x6d0f50`): `S^2` is the prepass S nested in the
// per-segment S, and 0.7 is the constant at `0x7ffd7c`.
fn warp_one(base: vec3<f32>, g: f32, s: f32) -> vec3<f32> {
    let s2 = s * s;
    if (g >= 0.0) {
        return mix(base, sky.sky1.rgb, (1.0 - g) * s2);
    }
    return mix(mix(base, sky.sky1.rgb, s), sky.sky0.rgb, 0.7 * (-g) * s2);
}

// ---- The painted lane ------------------------------------------------------------------------

fn hash3(p: vec3<i32>) -> f32 {
    var h = u32(p.x) * 374761393u + u32(p.y) * 668265263u + u32(p.z) * 2246822519u;
    h = (h ^ (h >> 13u)) * 1274126177u;
    h = h ^ (h >> 16u);
    return f32(h) * (1.0 / 4294967295.0);
}

fn vnoise3(p: vec3<f32>) -> f32 {
    let i = vec3<i32>(floor(p));
    let f = fract(p);
    let u = f * f * (3.0 - 2.0 * f);
    let a = mix(mix(hash3(i), hash3(i + vec3<i32>(1, 0, 0)), u.x),
                mix(hash3(i + vec3<i32>(0, 1, 0)), hash3(i + vec3<i32>(1, 1, 0)), u.x), u.y);
    let b = mix(mix(hash3(i + vec3<i32>(0, 0, 1)), hash3(i + vec3<i32>(1, 0, 1)), u.x),
                mix(hash3(i + vec3<i32>(0, 1, 1)), hash3(i + vec3<i32>(1, 1, 1)), u.x), u.y);
    return mix(a, b, u.z);
}

// One star layer: a jittered point per lattice cell around the unit sphere, `keep` the fraction of
// cells that hold one, twinkling on its own clock.
fn star_layer(dir: vec3<f32>, scale: f32, keep: f32, size: f32) -> vec3<f32> {
    let p = dir * scale;
    let c = vec3<i32>(floor(p));
    let h = hash3(c);
    if (h > keep) { return vec3<f32>(0.0); }
    let centre = vec3<f32>(c) + vec3<f32>(hash3(c + vec3<i32>(7, 1, 3)), hash3(c + vec3<i32>(2, 9, 5)), hash3(c + vec3<i32>(4, 4, 11)));
    let d = length(p - centre);
    let tw = 0.65 + 0.35 * sin(globals.time * (1.5 + 3.0 * h / keep) + h * 6283.0);
    let b = smoothstep(size, 0.0, d) * tw * (0.4 + 0.6 * fract(h * 917.0));
    // Most stars white, some warm, some blue.
    let k = fract(h * 53.0);
    let tint = select(select(vec3<f32>(1.0), vec3<f32>(1.0, 0.85, 0.7), k < 0.25), vec3<f32>(0.75, 0.85, 1.0), k > 0.8);
    return tint * b;
}

// ---- The custom night (sky system stage d, `warp.w` > 0) ------------------------------------------------------------

// The custom night's star class (C19): sizes spread per star, and real colours (orange giants, blue-white, pale gold).
fn star_fx(dir: vec3<f32>, scale: f32, keep: f32, size: f32, salt: i32) -> vec3<f32> {
    let p = dir * scale;
    let c = vec3<i32>(floor(p));
    let h = hash3(c + vec3<i32>(salt, 3 * salt, 7));
    if (h > keep) { return vec3<f32>(0.0); }
    let centre = vec3<f32>(c) + vec3<f32>(hash3(c + vec3<i32>(7, 1, 3 + salt)), hash3(c + vec3<i32>(2, 9 + salt, 5)), hash3(c + vec3<i32>(4 + salt, 4, 11)));
    let d = length(p - centre);
    let r = fract(h * 331.0);
    let sz = size * (0.55 + 0.9 * r * r);
    let tw = 0.70 + 0.30 * sin(globals.time * (2.0 + 4.0 * fract(h * 71.0)) + h * 6283.0);
    let b = (smoothstep(sz, 0.0, d) + 0.25 * smoothstep(sz * 2.2, 0.0, d)) * tw * (0.35 + 0.65 * fract(h * 917.0));
    let k = fract(h * 53.0);
    var tint = vec3<f32>(1.0, 0.98, 0.95);
    if (k < 0.16) { tint = vec3<f32>(1.0, 0.70, 0.45); }
    else if (k < 0.30) { tint = vec3<f32>(1.0, 0.90, 0.66); }
    else if (k > 0.72) { tint = vec3<f32>(0.62, 0.76, 1.0); }
    return tint * b;
}

// Hero stars: a very sparse lattice, each a soft core with four long diffraction spikes, pulsing slowly.
fn hero_stars(sd: vec3<f32>) -> vec3<f32> {
    let scale = 9.0;
    let p = sd * scale;
    let c = vec3<i32>(floor(p));
    let h = hash3(c + vec3<i32>(31, 17, 5));
    if (h > 0.06) { return vec3<f32>(0.0); }
    let centre = vec3<f32>(c) + 0.3 + 0.4 * vec3<f32>(hash3(c + vec3<i32>(3, 8, 1)), hash3(c + vec3<i32>(6, 2, 9)), hash3(c + vec3<i32>(1, 5, 4)));
    var o = p - centre;
    o -= sd * dot(o, sd);
    let ax = disc_axes(sd);
    let x = dot(o, ax[0]);
    let y = dot(o, ax[1]);
    let r = length(vec2<f32>(x, y));
    let spikes = max(exp(-abs(y) * 140.0) * exp(-abs(x) * 9.0), exp(-abs(x) * 140.0) * exp(-abs(y) * 9.0));
    let core = exp(-r * 70.0) * 1.6 + exp(-r * 18.0) * 0.25;
    let pulse = 0.8 + 0.2 * sin(globals.time * (0.6 + h * 20.0) + h * 900.0);
    let k = fract(h * 977.0);
    let tint = mix(vec3<f32>(0.80, 0.88, 1.0), vec3<f32>(1.0, 0.90, 0.78), step(0.6, k));
    return tint * (core + spikes * 0.9) * pulse;
}

// The nebula band: magenta and teal gas along a tilted great circle, cut by dark dust lanes.
// C19: the band's axis puts it high overhead all night (it crossed low behind the moon before).
const NEBULA_AXIS: vec3<f32> = vec3<f32>(0.207, -0.016, -0.978);
fn nebula(sd: vec3<f32>) -> vec3<f32> {
    let axis = NEBULA_AXIS;
    let d = dot(sd, axis);
    let g = exp(-pow(d / 0.26, 2.0));
    if (g < 0.01) { return vec3<f32>(0.0); }
    let n1 = vnoise3(sd * 4.0) * 0.55 + vnoise3(sd * 9.0 + 3.1) * 0.30 + vnoise3(sd * 21.0) * 0.15;
    let n2 = vnoise3(sd * 3.0 + 11.0) * 0.7 + vnoise3(sd * 8.0 + 5.0) * 0.3;
    let dens = smoothstep(0.32, 0.85, n1) * g;
    let col = mix(vec3<f32>(0.10, 0.34, 0.42), vec3<f32>(0.48, 0.14, 0.42), smoothstep(0.35, 0.70, n2));
    let dust = 1.0 - 0.60 * smoothstep(0.52, 0.72, vnoise3(sd * 16.0 + 7.0) * 0.7 + vnoise3(sd * 40.0) * 0.3) * g;
    // A pale core along the band's centre line.
    let core = exp(-pow(d / 0.08, 2.0)) * smoothstep(0.25, 0.8, n1) * vec3<f32>(0.26, 0.24, 0.30);
    // C19: a soft glow under the whole band, so it reads as one arc even where the gas is thin.
    let glow = g * g * vec3<f32>(0.016, 0.020, 0.038);
    return (col * dens * 0.70 + core + glow) * dust;
}

// One shooting star in time slot `s`: a short bright streak along a great circle, head first, the tail fading.
// The shower's radiant (C19): high in the sky, so a shower's streaks fan out across whatever the player looks at.
const RADIANT: vec3<f32> = vec3<f32>(-0.354, 0.866, -0.354);
fn meteor(dir: vec3<f32>, s: f32, slot_t: f32, chance: f32, shower: bool) -> f32 {
    let si = vec3<i32>(i32(s), 91, 7);
    if (hash3(si) > chance) { return 0.0; }
    let dur = 0.55 + 0.5 * hash3(si + vec3<i32>(0, 3, 0));
    let u = slot_t / dur;
    if (u > 1.0) { return 0.0; }
    let az = hash3(si + vec3<i32>(0, 5, 0)) * 6.2831853;
    let el = 0.30 + 0.45 * hash3(si + vec3<i32>(0, 6, 0));
    var start = vec3<f32>(cos(az) * cos(el), sin(el), sin(az) * cos(el));
    // Mostly falling: the path's plane normal is near horizontal.
    let side = normalize(cross(start, vec3<f32>(0.0, 1.0, 0.0)) + vec3<f32>(0.0, 0.0, 1e-4));
    let tilt = (hash3(si + vec3<i32>(0, 8, 0)) - 0.5) * 1.6;
    var axis = normalize(side * cos(tilt) + cross(side, start) * sin(tilt));
    if (shower) {
        // A shower: every streak starts near the radiant and runs straight away from it.
        let sp = vec3<f32>(hash3(si + vec3<i32>(0, 11, 0)), hash3(si + vec3<i32>(0, 12, 0)), hash3(si + vec3<i32>(0, 13, 0))) * 2.0 - 1.0;
        start = normalize(RADIANT + sp * 0.85);
        if (start.y < 0.15) { start = normalize(vec3<f32>(start.x, 0.15 + abs(start.y), start.z)); }
        let away = normalize(start - RADIANT * dot(start, RADIANT) + vec3<f32>(1e-4, 0.0, 0.0));
        axis = normalize(cross(start, away));
    }
    let along = cross(axis, start);
    let len = 0.22 + 0.25 * hash3(si + vec3<i32>(0, 9, 0));
    let head = u * len;
    let tail = 0.10 + 0.08 * hash3(si + vec3<i32>(0, 4, 0));
    let a = atan2(dot(dir, along), dot(dir, start));
    let off = abs(dot(dir, axis));
    if (dot(dir, start) < 0.0 || a > head || a < head - tail) { return 0.0; }
    let line = exp(-pow(off / 0.0024, 2.0)) + 0.20 * exp(-pow(off / 0.005, 2.0));
    let fade = (a - (head - tail)) / tail;
    let env = sin(3.14159 * min(u * 1.6, 1.0)) * (1.0 - smoothstep(0.75, 1.0, u));
    return line * fade * fade * max(env, 0.0) * select(2.2, 3.4, shower);
}

fn meteors(dir: vec3<f32>, rate: f32) -> vec3<f32> {
    var acc = 0.0;
    // A normal night: a chance of one every few seconds. A shower: four interleaved clocks, most slots firing.
    let shower = rate > 0.05;
    let n = select(1, 20, shower);
    for (var k = 0; k < n; k++) {
        let period = mix(4.0, 1.3, rate) + f32(k) * 0.37;
        let tt = globals.time + f32(k) * 17.3;
        let s = floor(tt / period) + f32(k) * 1000.0;
        acc += meteor(dir, s, tt - floor(tt / period) * period, mix(0.22, 0.85, rate), shower);
    }
    return vec3<f32>(0.92, 0.96, 1.0) * acc;
}

// Two orthonormal axes across a body's disc at `c`.
fn disc_axes(c: vec3<f32>) -> mat2x3<f32> {
    var r = cross(vec3<f32>(0.0, 1.0, 0.0), c);
    if (dot(r, r) < 1e-6) { r = vec3<f32>(1.0, 0.0, 0.0); }
    r = normalize(r);
    return mat2x3<f32>(r, cross(c, r));
}

// Rotate `v` about unit `k` by `a` (Rodrigues).
fn rotate(v: vec3<f32>, k: vec3<f32>, a: f32) -> vec3<f32> {
    let c = cos(a);
    let s = sin(a);
    return v * c + cross(k, v) * s + k * dot(k, v) * (1.0 - c);
}

// Aurora curtains, fragment-only: march a stack of horizontal planes, warp each hit sideways with
// noise, and keep thin bright folds; green low, violet high, fading toward the horizon.
fn aurora(dir: vec3<f32>) -> vec3<f32> {
    if (dir.y < 0.04) { return vec3<f32>(0.0); }
    let up = smoothstep(0.04, 0.30, dir.y);
    let t = globals.time * 0.05;
    var acc = vec3<f32>(0.0);
    let steps = 14;
    for (var i = 0; i < steps; i++) {
        let fi = f32(i) / f32(steps);
        let hgt = 1.0 + fi * 1.2;
        let p = dir.xz * (hgt / dir.y) * 0.25;
        let w = vnoise3(vec3<f32>(p * 0.9, t)) * 2.2 + vnoise3(vec3<f32>(p * 2.3, t * 1.7)) * 0.6;
        let band = abs(fract(p.x * 0.35 + w * 0.5) - 0.5);
        // Thin folds, broken into vertical rays along the curtain, gated to a few patches of sky.
        let rays = 0.55 + 0.45 * vnoise3(vec3<f32>(p.y * 9.0 + w * 4.0, fi * 0.5, t * 2.0));
        let fold = smoothstep(0.035, 0.0, band) * rays * smoothstep(0.35, 0.75, vnoise3(vec3<f32>(p * 0.5, t * 0.6 + 3.0)));
        let colr = mix(vec3<f32>(0.15, 1.0, 0.55), vec3<f32>(0.55, 0.25, 1.0), smoothstep(0.35, 1.0, fi));
        acc += colr * fold * (1.0 - fi) * 0.11;
    }
    return acc * up;
}

// The custom night's aurora (C19): tall curtains along a wavy base line low over the northern sky, sharp green lower
// edge, vertical rays, fading upward through violet. Seen plainly from the ground; adds to the sky only (no ground light).
fn aurora_fx(dir: vec3<f32>) -> vec3<f32> {
    if (dir.y < 0.0) { return vec3<f32>(0.0); }
    let el = asin(clamp(dir.y, 0.0, 1.0));
    let lxz = max(length(dir.xz), 1e-4);
    let cx = dir.xz / lxz;
    let az = atan2(cx.y, cx.x);
    let t = globals.time;
    // North (WoW +x) is Bevy -z.
    let north = smoothstep(-0.35, 0.55, -cx.y);
    var acc = vec3<f32>(0.0);
    for (var k = 0; k < 3; k++) {
        let fk = f32(k);
        let base = 0.08 + 0.06 * fk + 0.05 * sin(az * (2.0 + fk) + fk * 2.1 + t * 0.04) + 0.05 * (vnoise3(vec3<f32>(cx * 3.0 + fk * 7.0, t * 0.02)) - 0.5);
        let hgt = 0.20 + 0.12 * vnoise3(vec3<f32>(cx * 2.0 + 3.0, fk + t * 0.015));
        let u = (el - base) / hgt;
        if (u < -0.2 || u > 1.6) { continue; }
        let rays = 0.15 + 1.1 * pow(vnoise3(vec3<f32>(cx * (60.0 + 15.0 * fk), t * 0.35 + fk * 3.0)), 2.4);
        let lower = smoothstep(-0.10, 0.03, u);
        // A bright lower hem, then a long fade upward.
        let fade = exp(-max(u, 0.0) * 1.7) + 0.8 * exp(-pow(u / 0.12, 2.0));
        let span = smoothstep(0.30, 0.62, vnoise3(vec3<f32>(cx * 1.3 + fk * 5.0, fk + t * 0.008)));
        let colr = mix(vec3<f32>(0.18, 1.0, 0.55), vec3<f32>(0.62, 0.28, 1.0), smoothstep(0.30, 1.2, u));
        acc += colr * lower * fade * rays * span * (0.60 - 0.15 * fk);
    }
    return acc * mix(0.30, 1.0, north) * 0.95;
}

// Soft, layered cloud deck (own procedural noise, no texture): a domain-warped fbm on a plane high above the
// eye, thresholded by cloud cover, lit from the sun or moon by a second tap toward the light so the
// thick parts shade and the edges glow (silver lining). Returns rgb and alpha.
fn soft_clouds(dir: vec3<f32>, light: vec3<f32>, light_col: vec3<f32>, ambient: vec3<f32>, cover: f32) -> vec4<f32> {
    if (dir.y < 0.015) { return vec4<f32>(0.0); }
    let p = dir.xz / (dir.y + 0.22) * 0.9;
    let t = globals.time * 0.004;
    let warp = vec2<f32>(vnoise3(vec3<f32>(p * 0.7, t * 3.0)), vnoise3(vec3<f32>(p * 0.7 + 17.3, t * 3.0))) - 0.5;
    let q = p + warp * 0.9 + vec2<f32>(t, t * 0.4);
    var f = 0.0;
    var amp = 0.5;
    var fq = q;
    for (var i = 0; i < 4; i++) {
        f += vnoise3(vec3<f32>(fq, f32(i) * 3.1 + t)) * amp;
        fq = fq * 2.03 + 11.7;
        amp *= 0.5;
    }
    let thr = mix(0.78, 0.36, clamp(cover, 0.0, 1.0));
    let dens = smoothstep(thr, thr + 0.28, f);
    // One tap a little toward the light: a thinner cloud there means this one is sunlit.
    let ld = normalize(light.xz + vec2<f32>(1e-4, 0.0)) * 0.12;
    let f2 = vnoise3(vec3<f32>(q + ld, t)) * 0.5 + vnoise3(vec3<f32>((q + ld) * 2.03 + 11.7, 3.1 + t)) * 0.25 + 0.25 * f;
    let lit = clamp(0.5 + (f - f2) * 4.0, 0.0, 1.0);
    let body = mix(ambient * 0.8, ambient + light_col, lit);
    let rim = (1.0 - dens) * dens * 3.0 * light_col * 0.35;
    let fade = smoothstep(0.015, 0.2, dir.y);
    return vec4<f32>(body + rim, dens * 0.9 * fade);
}

// Hue-preserving highlight shoulder on the brightest channel (the day sky and cloud tops clipped to 255: no cloud
// detail, cyan horizon). Dark values pass through, so night and dusk are untouched.
fn sky_shoulder(c: vec3<f32>) -> vec3<f32> {
    let m = max(c.r, max(c.g, c.b));
    let mo = select(m, 0.62 + (m - 0.62) * 0.45, m > 0.62);
    return c * (mo / max(m, 0.0001));
}

fn painted_sky(dir: vec3<f32>) -> vec3<f32> {
    let up = dir.y;
    let h = max(up, 0.0);
    let sun = normalize(sky.sun.xyz);
    let moon = normalize(sky.moon.xyz);
    let sun_col = sky.tint.rgb;
    let storm = sky.weather.x;
    let cover = max(sky.weather.y, storm);
    // 1 with the sun well up, 0 by nautical twilight.
    let day = smoothstep(-0.18, 0.12, sun.y);
    // Golden hour: the sun near the horizon, either side of it.
    let golden = (1.0 - smoothstep(0.05, 0.40, sun.y)) * smoothstep(-0.25, -0.02, sun.y);

    // Gradient from the Light.dbc stops, eased the way the eye sees an open sky: a broad pale band
    // near the horizon, the deep colour only toward the zenith.
    let hor = mix(sky.sky4.rgb, sky.sky3.rgb, 0.35);
    let mid = sky.sky2.rgb;
    let zen = sky.sky0.rgb;
    var col = mix(hor, mid, 1.0 - exp(-h * 7.0));
    col = mix(col, mix(sky.sky1.rgb, zen, 0.6), smoothstep(0.12, 0.65, h));
    col = mix(col, zen, smoothstep(0.55, 1.0, h));
    // Below the eye line the fog colour, so the dome meets the world's haze.
    col = mix(col, sky.fog.rgb, smoothstep(0.0, -0.06, up));

    // Overcast lane (extra.w): heavy cover is one soft grey deck from the fog colour, darker
    // overhead and lighter to the horizon, the same grey `cloud.wgsl` paints, so no seam shows.
    let heavy = smoothstep(0.55, 0.95, cover) * sky.extra.w;
    col = mix(col, sky.fog.rgb * mix(1.06, 0.78, smoothstep(0.0, 0.6, h)), heavy);

    // Night lane (extra.z): once the sun is well down the sky is a deep blue with a faint glow
    // along the horizon, never the black of a dark Light.dbc stop.
    let dark = (1.0 - smoothstep(-0.16, -0.02, sun.y)) * sky.extra.z;
    let night_col = mix(vec3<f32>(0.012, 0.020, 0.052), vec3<f32>(0.090, 0.110, 0.195), exp(-h * 7.0)); // 2026-12-11: a brighter horizon glow, so the castle and tree line read as a silhouette against it
    col = mix(col, max(col, night_col), dark * (1.0 - 0.5 * heavy));

    // Rayleigh-ish: the horizon whitens through the thick air, by day.
    let air = exp(-h * 22.0);
    col = mix(col, vec3<f32>(0.90, 0.94, 1.0), 0.22 * air * day * (1.0 - 0.6 * storm));

    // Mie forward scatter around the sun: a wide glow and a tight aureole, in its colour.
    let cs = dot(dir, sun);
    let fwd = max(cs, 0.0);
    // Mixed toward a warm gold rather than added: orange added onto blue reads hot pink.
    // 2026-12-07 (lab proof build-8 sky-noon-up): with the sun high the wide lobe turned half the sky toward it pale
    // gold-white (it was hidden under the painted domes until now). A high sun keeps a tighter, weaker glow; the low
    // sun's wide golden glow is unchanged.
    let high = smoothstep(0.22, 0.62, sun.y); // was 0.30..0.80: the 10:00 sun kept the wide yellow glow (lab proof build-19)
    // 2026-12-07 (lab proof noon-sun-1): at noon the sun was a pale yellow blob 30 degrees wide with a pink edge and a
    // disc greyer than its own glow. A high sun now keeps only the tight aureole, in white rather than gold.
    let mie = pow(fwd, mix(11.0, 16.0, high)) * mix(0.17, 0.04, high) + pow(fwd, 60.0) * mix(0.30, 0.07, high) + pow(fwd, 400.0) * 0.45;
    let gold = mix(mix(sun_col, vec3<f32>(1.0, 0.80, 0.50), 0.5), vec3<f32>(1.0, 0.98, 0.93), high * 0.85);
    col = mix(col, gold, clamp(mie, 0.0, 0.85) * smoothstep(-0.12, 0.02, sun.y) * (1.0 - 0.85 * storm));
    // Golden hour: the low sky warms on the sun's side and blushes rose opposite it.
    let az_sun = normalize(vec2<f32>(sun.x, sun.z) + vec2<f32>(1e-5, 0.0));
    let az_dir = normalize(vec2<f32>(dir.x, dir.z) + vec2<f32>(1e-5, 0.0));
    // Clamped: exactly opposite the sun the dot rounds to a hair under -1, `side` goes below 0 and `pow` of a negative
    // base is not a number, which drew a dotted black line down that one bearing (lab proof-1207 build-47 to 49).
    let side = clamp(dot(az_sun, az_dir) * 0.5 + 0.5, 0.0, 1.0); // 1 toward the sun, 0 away
    let band = exp(-h * 4.5);
    // Gold-orange toward the sun, a soft blue with a faint rose blush away from it.
    let warm = mix(vec3<f32>(0.62, 0.62, 0.72), vec3<f32>(1.0, 0.64, 0.30), pow(side, 1.6));
    col = mix(col, warm, band * golden * (0.25 + 0.45 * pow(side, 3.0)) * (1.0 - 0.8 * storm));

    // Dusk gradient (render lane round 2; PS16: "uniform brown-orange wash"): a violet-blue climbing overhead, a rose band
    // between it and the orange horizon, and the cool side of the sky away from the sun, so the sky has a colour ramp.
    {
        let violet = vec3<f32>(0.26, 0.30, 0.60);
        col = mix(col, mix(col, violet, 0.60), golden * smoothstep(0.16, 0.70, h) * (1.0 - 0.8 * storm));
        let rose = vec3<f32>(0.90, 0.44, 0.52);
        let rose_band = smoothstep(0.06, 0.20, h) * (1.0 - smoothstep(0.20, 0.50, h));
        col = mix(col, rose, golden * 0.30 * rose_band * (0.35 + 0.65 * pow(side, 1.5)) * (1.0 - 0.8 * storm));
        col = mix(col, vec3<f32>(0.46, 0.50, 0.74), golden * 0.30 * (1.0 - side) * exp(-h * 5.0) * (1.0 - 0.8 * storm));
    }

    // Stars and a faint milky band, behind everything else; they fade out with the dawn.
    // The reference star curve shows them only 22:30 to 04:30; the night lane follows the sun.
    // `warp.w`: the custom night (0 off, else 1 + meteor rate), plus 4 when the cloud actors draw the clouds.
    let actors = sky.warp.w > 3.5;
    let nfx = select(sky.warp.w, sky.warp.w - 4.0, actors);
    let fx = nfx > 0.5;
    let night = max(sky.tint.w, dark) * (1.0 - storm) * (1.0 - 0.7 * sky.weather.y) * smoothstep(0.0, 0.18, h);
    if (night > 0.001) {
        // The field turns once a game day about a tilted pole.
        let pole = normalize(vec3<f32>(0.0, 0.8, 0.6));
        let sd = rotate(dir, pole, sky.extra.x);
        var stars = star_layer(sd, 120.0, 0.16, 0.16) * 1.4 + star_layer(sd, 260.0, 0.10, 0.13) * 0.8;
        // The band: a tilted great circle, broken by noise.
        let axis = normalize(vec3<f32>(0.35, 0.55, 0.76));
        let g = exp(-pow(dot(sd, axis) / 0.22, 2.0));
        let n = vnoise3(sd * 6.0) * 0.6 + vnoise3(sd * 15.0) * 0.4;
        var milky = g * smoothstep(0.35, 0.85, n) * vec3<f32>(0.20, 0.20, 0.30);
        stars += star_layer(sd, 420.0, 0.35 * g, 0.12) * 0.5;
        if (fx) {
            // The custom night: a bright magnitude class, hero stars, the coloured band, shooting stars; C19 a denser
            // field with spread sizes and colours, thickest along the band.
            let gb = exp(-pow(dot(sd, NEBULA_AXIS) / 0.22, 2.0));
            milky = nebula(sd) * (1.0 - 0.8 * pow(max(dot(dir, moon), 0.0), 5.0));
            stars += star_layer(sd, 48.0, 0.10, 0.20) * 1.5 + star_layer(sd, 420.0, 0.9 * gb, 0.10) * 0.35 + hero_stars(sd);
            stars += star_fx(sd, 90.0, 0.22, 0.17, 3) * 1.6 + star_fx(sd, 190.0, 0.28 + 0.4 * gb, 0.15, 5) * 0.9;
            stars += meteors(dir, nfx - 1.0);
        }
        col += (stars + milky) * night;
        if (sky.extra.y > 0.0) {
            col += select(aurora(dir), aurora_fx(dir), fx) * sky.extra.y * night;
        }
    }

    // Soft clouds over the stars: moon-lit silver at night, warm-white by day (the painted day dome
    // draws over this lane, so it is mostly the night sky's). Off on the custom night when the cloud actors draw the
    // clouds (C19: these were the smoky night blobs with pale rims).
    if (!(fx && actors)) {
        let by_sun = smoothstep(-0.12, 0.05, sun.y);
        let ldir = normalize(mix(moon, sun, by_sun));
        let lcol = mix(vec3<f32>(0.20, 0.25, 0.36) * smoothstep(-0.05, 0.15, moon.y) * (0.3 + 0.7 * mix(0.5 - 0.5 * cos(sky.moon.w * 6.2831853), 1.0, 0.3)), sun_col * mix(vec3<f32>(1.0, 0.92, 0.80), vec3<f32>(1.0, 0.99, 0.97), high) * mix(0.75, 0.82, high), by_sun); // high sun: white cloud tops, not tan (lab proof build-19)
        let amb = mix(vec3<f32>(0.018, 0.026, 0.05), col * 0.85 + vec3<f32>(0.10, 0.10, 0.12), by_sun);
        let cl = soft_clouds(dir, ldir, lcol, amb, max(0.18, cover) * 0.9 * (1.0 - storm));
        col = mix(col, cl.rgb, cl.a * (1.0 - 0.6 * heavy));
    }

    // The moon: a lit sphere by the phase, faint by day, with a soft cool glow at night.
    let cm = dot(dir, moon);
    let moon_r = radians(select(2.6, 3.4, fx));
    let moon_vis = smoothstep(-0.02, 0.06, moon.y) * (1.0 - 0.9 * cover);
    let phase_a = sky.moon.w * 6.2831853;
    let illum = 0.5 - 0.5 * cos(phase_a); // lit fraction
    let night_k = 1.0 - day;
    if (moon_vis > 0.0) {
        col += vec3<f32>(0.62, 0.70, 0.95) * (pow(max(cm, 0.0), 1500.0) * 0.32 + pow(max(cm, 0.0), 180.0) * 0.16 + pow(max(cm, 0.0), 30.0) * 0.05 + pow(max(cm, 0.0), 8.0) * 0.05 * sky.extra.z)
            * illum * night_k * moon_vis;
        if (fx) {
            // A wide soft halo and a faint 22-degree ring, cool white.
            let ang = acos(clamp(cm, -1.0, 1.0));
            let ring = exp(-pow((ang - radians(22.0)) / radians(2.0), 2.0)) * 0.012;
            col += vec3<f32>(0.70, 0.78, 1.0) * (pow(max(cm, 0.0), 60.0) * 0.12 + ring) * illum * night_k * moon_vis;
        }
        if (cm > cos(moon_r * 1.1)) {
            let ax = disc_axes(moon);
            let uv = vec2<f32>(dot(dir, ax[0]), dot(dir, ax[1])) / sin(moon_r);
            let r2 = dot(uv, uv);
            if (r2 < 1.0) {
                let nrm = vec3<f32>(uv, sqrt(1.0 - r2));
                // Light from behind (new) round to in front (full), swinging across the disc.
                let ldir = vec3<f32>(sin(phase_a), 0.0, -cos(phase_a));
                let lit = smoothstep(-0.20, 0.34, dot(nrm, ldir)); // 2026-12-12: a soft, curved terminator (PS16: hard straight edge)
                var maria = 0.70 + 0.30 * (vnoise3(vec3<f32>(uv * 3.2, 1.7)) * 0.65 + vnoise3(vec3<f32>(uv * 9.0, 4.1)) * 0.35);
                if (fx) {
                    // The custom night's moon: darker seas and a scatter of soft craters, so it never reads as a flat disc.
                    let seas = smoothstep(0.45, 0.70, vnoise3(vec3<f32>(uv * 2.4, 7.3)) * 0.7 + vnoise3(vec3<f32>(uv * 5.5, 2.2)) * 0.3);
                    let cr = smoothstep(0.80, 0.92, vnoise3(vec3<f32>(uv * 14.0, 9.1)));
                    maria = (0.80 + 0.20 * vnoise3(vec3<f32>(uv * 18.0, 3.3))) * (1.0 - 0.38 * seas) * (1.0 - 0.18 * cr);
                }
                let limb = 0.75 + 0.25 * nrm.z;
                let surf = vec3<f32>(0.84, 0.84, 0.80) * maria * limb * lit + vec3<f32>(0.10, 0.12, 0.18) * (1.0 - lit);
                let edge = smoothstep(1.0, 0.92, r2);
                // By day the unlit side shows sky, the lit side a pale ghost.
                let a = edge * mix(1.0, lit * 0.45, day) * moon_vis;
                col = mix(col, surf, a);
            }
        }
    }

    // The sun: a hot disc with a soft limb, a tight halo and bloom, warmer and larger when low.
    let sun_vis = smoothstep(-0.03, 0.02, sun.y) * (1.0 - 0.92 * storm);
    // The disc is drawn after the highlight shoulder so it stays the brightest thing in the sky.
    var disc_k = 0.0;
    var disc_col = vec3<f32>(1.0);
    if (sun_vis > 0.0) {
        let r = radians(1.25) * mix(1.0, max(sky.weather.w, 1.0), 0.45);
        let ang = acos(clamp(cs, -1.0, 1.0));
        let core = mix(vec3<f32>(1.0, 0.98, 0.92), vec3<f32>(1.0, 0.72, 0.40), golden);
        let disc = smoothstep(r * 1.06, r * 0.88, ang);
        let limb = 1.0 - 0.25 * pow(clamp(ang / r, 0.0, 1.0), 2.0);
        let halo = exp(-ang / (r * 1.4)) * 0.55 + exp(-ang / (r * 6.0)) * 0.22;
        col = mix(col, mix(gold, core, 0.5), clamp(halo, 0.0, 1.0) * sun_vis);
        disc_k = disc * sun_vis;
        disc_col = min(core * (0.9 + 0.1 * limb) * 1.02, vec3<f32>(1.0));
    }

    // Lightning: the whole sky lights cold.
    col = mix(col, vec3<f32>(0.80, 0.85, 1.0), sky.weather.z * 0.55);
    return mix(sky_shoulder(col), disc_col, disc_k);
}

@fragment
fn fragment(in: VertexOutput) -> @location(0) vec4<f32> {
    let dir = normalize(in.world_position.xyz - view.world_position.xyz);
    let elev = degrees(asin(clamp(dir.y, -1.0, 1.0))); // −90..90, 0 = horizon
    if (sky.sun.w > 0.5) {
        var p = painted_sky(dir);
        if (sky.warp.z > 0.5) {
            let g = max(p, vec3<f32>(0.0));
            p = select(pow((g + vec3<f32>(0.055)) / 1.055, vec3<f32>(2.4)), g / 12.92, g <= vec3<f32>(0.04045));
        }
        return vec4<f32>(p, 1.0);
    }

    // Dawn/dusk warp (`0x6d0f50`): only the four mid rings, never the apex or the fog rim, and
    // never brighter. The reference bakes it per vertex at 24 azimuth segments and interpolates,
    // hence the lerp of two segments; `+ 0.125` puts the sun bearing at glow phase 0.125.
    var s1 = sky.sky1.rgb;
    var s2c = sky.sky2.rgb;
    var s3 = sky.sky3.rgb;
    var s4 = sky.sky4.rgb;
    let warp_s = sky.warp.x;
    if (warp_s > 0.0) {
        let az = fract((atan2(dir.z, dir.x) - sky.warp.y) / 6.2831853 + 0.125);
        let seg = az * 24.0; // 24 azimuth segments, like the dome vertices
        let s0 = floor(seg);
        let f = seg - s0;
        let g0 = azimuth_glow(s0 / 24.0);
        let g1 = azimuth_glow((s0 + 1.0) / 24.0);
        s1 = mix(warp_one(sky.sky1.rgb, g0, warp_s), warp_one(sky.sky1.rgb, g1, warp_s), f);
        s2c = mix(warp_one(sky.sky2.rgb, g0, warp_s), warp_one(sky.sky2.rgb, g1, warp_s), f);
        s3 = mix(warp_one(sky.sky3.rgb, g0, warp_s), warp_one(sky.sky3.rgb, g1, warp_s), f);
        s4 = mix(warp_one(sky.sky4.rgb, g0, warp_s), warp_one(sky.sky4.rgb, g1, warp_s), f);
    }

    // Elevation gradient, linear between rings like the reference's Gouraud-shaded dome.
    var col: vec3<f32>;
    if (elev <= 0.0) {
        col = sky.fog.rgb; // horizon and below = fog colour (row 7), unwarped
    } else if (elev < 1.8) {
        col = mix(sky.fog.rgb, s4, elev / 1.8);
    } else if (elev < 3.7) {
        col = mix(s4, s3, (elev - 1.8) / (3.7 - 1.8));
    } else if (elev < 9.8) {
        col = mix(s3, s2c, (elev - 3.7) / (9.8 - 3.7));
    } else if (elev < 16.8) {
        col = mix(s2c, s1, (elev - 9.8) / (16.8 - 9.8));
    } else {
        col = mix(s1, sky.sky0.rgb, (elev - 16.8) / (90.0 - 16.8)); // warped ring1 to the raw apex
    }

    // Raw gamma out: the reference draws the sky as raw DBC bytes, sRGB off (`0x6d4940`).
    var rgb = col;
    if (sky.warp.z > 0.5) {
        // The linear-HDR lane (`ModernLighting::linear_hdr`): decode to linear light at the exit.
        let g = max(rgb, vec3<f32>(0.0));
        rgb = select(pow((g + vec3<f32>(0.055)) / 1.055, vec3<f32>(2.4)), g / 12.92, g <= vec3<f32>(0.04045));
    }
    return vec4<f32>(rgb, 1.0);
}
