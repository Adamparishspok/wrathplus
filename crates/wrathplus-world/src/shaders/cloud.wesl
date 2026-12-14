// The cloud dome. The kernel's texture (`0x58ac70`) still sets WHERE clouds are (coverage in alpha,
// the time-of-day gradient and sun glow in rgb), but it is only 128x128 and 4 octaves, which read as
// blurry smears. This stage keeps it as the large-scale layout and adds the shape: a planar-projected
// 6-octave fbm with a soft threshold (billowy edges), a self-shadow tap toward the sun (lit tops,
// shaded bellies, bright rims) and a slow drift. Depth is the far pin in `sky_vertex.wgsl`.

import bevy_pbr::render::forward_io::VertexOutput;
import bevy_pbr::render::mesh_view_bindings::globals;
import bevy_pbr::render::mesh_view_bindings::lights;
import bevy_pbr::render::mesh_view_bindings::view;

@group(constants::MATERIAL_BIND_GROUP) @binding(100) var cloud_tex: texture_2d<f32>;
@group(constants::MATERIAL_BIND_GROUP) @binding(101) var cloud_samp: sampler;
// The painted lane (`PaintedSky`), all zero when off: weather x on, y cover, z flash, w storm;
// light rgb the sun or moon colour, w 1 by day.
struct CloudWeather {
    weather: vec4<f32>,
    light: vec4<f32>,
    deck: vec4<f32>, // the overcast deck: rgb the fog colour, w 1 on
    l2: vec4<f32>,   // LAB_LIGHT2: x 1 on (cloud volume lane), else the stock look
};
@group(constants::MATERIAL_BIND_GROUP) @binding(102) var<uniform> cw: CloudWeather;
// The half-resolution volumetric lane (`cloud_march.wgsl`), read when `weather.x` is 3:
// r opacity, g lit share, b thickness, a cirrus.
@group(constants::MATERIAL_BIND_GROUP) @binding(103) var march_tex: texture_2d<f32>;
@group(constants::MATERIAL_BIND_GROUP) @binding(104) var march_samp: sampler;

// Hue-preserving highlight shoulder on the brightest channel (the day sky and cloud tops clipped to 255: no cloud
// detail, cyan horizon). Dark values pass through, so night and dusk are untouched.
fn sky_shoulder(c: vec3<f32>) -> vec3<f32> {
    let m = max(c.r, max(c.g, c.b));
    let mo = select(m, 0.62 + (m - 0.62) * 0.45, m > 0.62);
    return c * (mo / max(m, 0.0001));
}

fn to_srgb(c: vec3<f32>) -> vec3<f32> {
    let lo = c * 12.92;
    let hi = 1.055 * pow(max(c, vec3<f32>(0.0)), vec3<f32>(1.0 / 2.4)) - 0.055;
    return select(hi, lo, c <= vec3<f32>(0.0031308));
}

// Clouds rebuild: a soft highlight roll-off from 0.8 (lit tops stay white, not clipped, and keep their hue).
fn soft_clip(c: vec3<f32>) -> vec3<f32> {
    let m = max(c.r, max(c.g, c.b));
    let mo = select(m, 0.8 + 0.2 * (1.0 - exp(-(m - 0.8) / 0.2)), m > 0.8);
    return c * (mo / max(m, 0.0001));
}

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
        // Rotate a little each octave so the lattice axes do not line up.
        p = vec2<f32>(p.x * 1.6 + p.y * 1.2, p.y * 1.6 - p.x * 1.2) + vec2<f32>(7.3, 3.1);
        a *= 0.5;
    }
    return s / norm;
}

// Cellular (Worley) noise, 0 at a cell point to about 1 far from any: round lumps for cauliflower edges.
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

// Volumetric lane: cloud density at deck position `q` and height `hn` (0 base, 1 top) in the slab. Flat base,
// tops that thin with height (a higher threshold), edges eaten into round lumps by cellular noise.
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

@fragment
fn fragment(in: VertexOutput) -> @location(0) vec4<f32> {
    let texel = textureSample(cloud_tex, cloud_samp, in.uv);
    let painted = cw.weather.x > 0.5;
    // The cap is recentred, so its normal is not the view ray; the painted lane projects along the
    // real ray, so the deck meets the horizon fade instead of ending in the mesh rim's hard edge.
    let ray = normalize(in.world_position.xyz - view.world_position.xyz);
    let dir = select(normalize(in.world_normal), ray, painted);
    var a_rim = 1.0;
    @if(VERTEX_COLORS) a_rim = in.color.a; // the dome's rim fade (ring alphas)
    // Clouds rebuild (`l2.y`, on unless LAB_CLOUDS_OLD=1): the march (cloud_march.wgsl `march_v2`) carries premultiplied
    // linear radiance and alpha from a real ray march; here it is only decoded to the frame's space and composited.
    // No rim, edge or slope terms: a cloud's edge is wherever its density thins.
    if cw.weather.x > 2.5 && cw.l2.y > 0.5 {
        let suv = (in.position.xy - view.viewport.xy) / view.viewport.zw;
        let m = textureSampleLevel(march_tex, march_samp, suv, 0.0);
        let a0 = clamp(m.a, 0.0, 1.0);
        var c = max(m.rgb, vec3<f32>(0.0)) / max(a0, 1e-4);
        if cw.l2.z < 0.5 {
            c = to_srgb(c);
        }
        c = soft_clip(c);
        var a = a0 * a_rim;
        let cover = max(cw.weather.y, cw.weather.w);
        let heavy = smoothstep(0.55, 0.95, cover) * cw.deck.w;
        if heavy > 0.0 {
            let pd = ray.xz / (ray.y * 0.85 + 0.10) * 1.9 + vec2<f32>(0.010, 0.004) * globals.time;
            var deck = cw.deck.rgb * mix(1.06, 0.78, smoothstep(0.0, 0.6, ray.y));
            deck *= 0.93 + 0.14 * fbm(pd * 0.7 + vec2<f32>(2.1, 8.4), 4);
            // The marched clouds still show through the deck as darker billows.
            deck = mix(deck, c * 0.85, 0.35 * a0);
            c = mix(c, deck, heavy);
            a = mix(a, a_rim * smoothstep(0.0, 0.10, ray.y), heavy);
        }
        c = mix(c, vec3<f32>(0.85, 0.88, 1.0), cw.weather.z * 0.7);
        return vec4<f32>(c * a, a);
    }

    // Planar projection: clouds shrink toward the horizon, as on a flat deck.
    let drift = vec2<f32>(0.010, 0.004) * globals.time;
    let p = dir.xz / (dir.y * 0.85 + 0.10) * 1.9 + drift;

    let n = fbm(p, 6);
    let cover = max(cw.weather.y, cw.weather.w);
    // The kernel's coverage (near binary: its tone curve saturates) lowers the threshold where it is
    // dense; the painted lane's weather cover lowers it further, to a closed deck at 1.
    var thr = 0.585 - 0.09 * texel.a;
    if painted {
        // The 128-texel kernel only nudges the threshold here: at full weight its near-binary
        // coverage cut blocky outlines low in the sky. Weather cover closes the deck.
        thr = 0.555 - 0.035 * texel.a - 0.36 * cover;
    }
    // Edges soften toward the horizon, where the projection stretches the noise.
    let soft = select(0.0, 0.14 * (1.0 - smoothstep(0.0, 0.35, dir.y)), painted);
    var body = smoothstep(thr, thr + 0.09 + soft, n); // crisp-ish billowy edge
    var thick = smoothstep(thr, thr + 0.22, n); // 0 at the rim, 1 in the core

    // One tap toward the sun: thinner there means this is a sun-facing edge.
    var l = vec3<f32>(0.3, 0.8, 0.3);
    if lights.n_directional_lights > 0u {
        l = lights.directional_lights[0].direction_to_light;
    }
    let toward = normalize(l.xz + vec2<f32>(0.0001, 0.0001));
    let n_sun = fbm(p + toward * 0.10, 4);
    var lit = clamp(0.55 + (n - n_sun) * 7.0, 0.0, 1.0) * (1.0 - 0.6 * thick);
    // `weather.x` 2: the volumetric lane (`PaintedSky::volume`, the lab's `[look] cloud_volume`).
    let vol = cw.weather.x > 1.5;
    var cirrus = 0.0;
    // `weather.x` 3: the same lane, marched at half resolution and blended over frames in its own pass
    // (`PaintedSky::volume_lowres`); one filtered read here in place of the march.
    if vol && cw.weather.x > 2.5 {
        let suv = (in.position.xy - view.viewport.xy) / view.viewport.zw;
        let m = textureSampleLevel(march_tex, march_samp, suv, 0.0);
        // Round 4: the half-resolution alpha is bilinear, so its edge is a soft ramp; a threshold on it gives a clear silhouette
        // with a smooth contour (ChatGPT round 3: clouds "flat and blurry", 3/10).
        body = smoothstep(0.16, 0.56, m.r);
        lit = m.g;
        thick = m.b;
        cirrus = m.a;
        if cw.l2.x > 0.5 {
            // LAB_LIGHT2 cloud volume (the rater: "flat outlined cut-outs"). The march's alpha is a soft field; its slope
            // toward the sun's side of the screen gives each pixel a lit side and a shaded side at two scales (a pixel
            // with cloud toward the sun and none away from it sits under the mass; one with none toward the sun is a lit
            // top or flank). Edges are a long soft ramp, not a threshold, so no outline survives.
            var sdir = vec2<f32>(0.0, -1.0);
            let sc = view.clip_from_world * vec4<f32>(view.world_position.xyz + normalize(l) * 100.0, 1.0);
            if sc.w > 0.0 {
                let su = sc.xy / sc.w * vec2<f32>(0.5, -0.5) + vec2<f32>(0.5);
                let dd = (su - suv) * view.viewport.zw;
                if length(dd) > 30.0 {
                    sdir = normalize(dd);
                }
            }
            let px = vec2<f32>(1.0) / view.viewport.zw;
            let o1 = sdir * px * 6.0;
            let o2 = sdir * px * 20.0;
            let g1 = textureSampleLevel(march_tex, march_samp, suv + o1, 0.0).r - textureSampleLevel(march_tex, march_samp, suv - o1, 0.0).r;
            let g2 = textureSampleLevel(march_tex, march_samp, suv + o2, 0.0).r - textureSampleLevel(march_tex, march_samp, suv - o2, 0.0).r;
            body = smoothstep(0.02, 0.70, m.r);
            // A third, wide tap: the light falls off across the whole mass, not only in a line along its edge.
            let o3 = sdir * px * 64.0;
            let g3 = textureSampleLevel(march_tex, march_samp, suv + o3, 0.0).r - textureSampleLevel(march_tex, march_samp, suv - o3, 0.0).r;
            lit = clamp(lit + 0.16 - g1 * 1.9 - g2 * 2.0 - g3 * 1.6, 0.0, 1.0);
        }
    } else if vol {
        // Several samples through the slab's depth; at each, three taps toward the sun attenuate its light.
        let steps = i32(clamp(8.0 + 22.0 * (1.0 - dir.y), 8.0, 28.0));
        const SLAB: f32 = 0.26; // slab thickness as a share of the base height
        let pd = dir.xz / (dir.y * 0.85 + 0.10) * 1.9 * 2.4; // a higher deck: more, smaller clouds
        let ln = normalize(l);
        let dq = ln.xz * 1.9 * 2.4 * 0.085;
        let dh = ln.y * 0.085 / SLAB;
        let jit = fract(52.9829189 * fract(dot(in.position.xy, vec2<f32>(0.06711056, 0.00583715))));
        var acc = 0.0;
        var light = 0.0;
        var od_total = 0.0;
        for (var i = 0; i < steps; i++) {
            let hn = (f32(i) + jit) / f32(steps);
            let q = pd * (1.0 + 0.04 * hn) + drift * 2.4;
            let d = vol_dens(q, hn, thr, 5);
            if d > 0.01 {
                var od = 0.0;
                for (var j = 1; j <= 3; j++) {
                    od += vol_dens(q + dq * f32(j), hn + dh * f32(j), thr, 3);
                }
                let t_sun = exp(-od * 2.0);
                let a_i = 1.0 - exp(-d * 16.0 / f32(steps));
                // Bases sit in the cloud's own shade; tops take the sun and the sky.
                light += (1.0 - acc) * a_i * (t_sun * 0.86 + 0.16 * hn + 0.05) * (0.60 + 0.40 * smoothstep(0.0, 0.5, hn));
                acc += (1.0 - acc) * a_i;
                od_total += d * 8.0 / f32(steps);
            }
            if acc > 0.97 {
                break;
            }
        }
        cirrus = smoothstep(thr + 0.08, thr + 0.34, fbm(vec2<f32>(p.x * 0.8 + p.y * 0.15, p.y * 1.25) + (vec2<f32>(fbm(p * 0.35 + vec2<f32>(3.0, 7.0), 3), fbm(p * 0.35 + vec2<f32>(9.0, 1.0), 3)) - 0.5) * 1.6 + vec2<f32>(11.0, 4.0), 5)) * 0.24 * (1.0 - acc);
        body = acc;
        lit = clamp(light / max(acc, 0.001), 0.0, 1.0);
        thick = 1.0 - exp(-od_total * 0.55);
    }

    // The marched lane (3) carries its own detail and lighting (cloud_march.wgsl); the hash-noise finish below
    // crisped its edges into cut-outs, so only the in-dome lane (2) still gets it.
    if vol && cw.weather.x < 2.5 {
        // Full-resolution finish on the marched result (ChatGPT, build 46: "boundaries look blurry and smeared",
        // "flat, opaque cutouts"). The half-resolution march cannot carry fine detail, so it is added here:
        // the rim is eaten by a fine noise and the alpha step tightened, and a relief term (the noise's slope
        // toward the sun) puts lit and shaded billows inside the mass.
        let pf = p * 2.4;
        let fine = fbm(pf * 3.1 + vec2<f32>(1.7, 6.1), 3);
        body = smoothstep(0.05, 0.80, body - (1.0 - body) * fine * 0.45);
        let relief = fbm(pf * 0.75 + vec2<f32>(8.3, 2.9), 3) - fbm(pf * 0.75 + vec2<f32>(8.3, 2.9) + toward * 0.11, 3);
        // Low in the sky the deck is seen edge-on and the relief squashes into horizontal bands: it fades out there.
        lit = clamp(lit + relief * 4.5 * thick * smoothstep(0.10, 0.42, dir.y), 0.0, 1.0);
    }

    // Kernel colour carries the hour's tint and glow; light it up or shade it down.
    let base = texel.rgb;
    let bright = mix(base, vec3<f32>(1.0), 0.25);
    let belly = base * vec3<f32>(0.50, 0.58, 0.80);
    var col = mix(belly, bright, lit);
    let vol_l2 = cw.l2.x > 0.5 && cw.weather.x > 2.5;
    let rimk = select(1.0, 0.30, vol_l2); // LAB_LIGHT2: no bright outline round the clouds
    col += base * (1.0 - thick) * 0.22 * rimk; // thin rim glows
    if painted {
        // Lit by the sun or moon colour, silver-lined; heavy weather darkens the bellies to slate.
        // 2026-12-07 (lab proof build-20): by day the kernel's cream tint read as tan, dirty clouds under a high sun.
        // With the sun high the cloud's own colour goes most of the way to a neutral white; dawn and dusk keep theirs.
        let high = smoothstep(0.22, 0.62, l.y) * cw.light.w;
        let grey0 = dot(texel.rgb, vec3<f32>(0.3, 0.5, 0.2));
        let base = mix(texel.rgb, vec3<f32>(min(grey0 * 1.12, 1.0)) * vec3<f32>(0.985, 0.995, 1.0), 0.75 * high);
        let lc = mix(cw.light.rgb, vec3<f32>(1.0, 0.99, 0.97), 0.7 * high);
        let top = mix(base, lc, select(0.25, 0.42 + 0.30 * (1.0 - high), vol && cw.weather.x > 2.5));
        let under_c = select(vec3<f32>(0.62, 0.66, 0.80), select(vec3<f32>(0.50, 0.57, 0.76), vec3<f32>(0.36, 0.46, 0.72), vol_l2), cw.weather.x > 2.5);
        // Round 4: at a low sun the shaded base is a warm rose-violet, not the noon blue-grey (it read pastel blue on a pink dusk).
        let low_sun = (1.0 - smoothstep(0.04, 0.40, l.y)) * select(0.0, 1.0, cw.weather.x > 2.5);
        let under = base * mix(mix(under_c, vec3<f32>(0.66, 0.50, 0.60), 0.75 * low_sun), vec3<f32>(0.38, 0.40, 0.46), cw.weather.w);
        col = mix(under * select(1.0, select(0.80, select(0.94, 0.80, vol_l2), cw.weather.x > 2.5), vol), top, select(lit, lit * lit * (3.0 - 2.0 * lit), vol));
        col += lc * (1.0 - thick) * 0.12 * (1.0 - 0.7 * cw.weather.w) * rimk;
        col *= 1.0 - 0.35 * cw.weather.w * thick;
        if vol && cw.weather.x > 2.5 {
            // Low sun: less light on the cloud, and a warm cast on all of it (the pale grey read as day at dusk).
            col *= mix(0.60, 1.0, smoothstep(0.04, 0.45, l.y)) * mix(vec3<f32>(1.0, 0.88, 0.78), vec3<f32>(1.0), smoothstep(0.04, 0.40, l.y));
        }
        // Internal billows, so a thick core is never one flat grey.
        if !(vol && cw.weather.x > 2.5) {
            col *= 0.86 + 0.28 * fbm(p * 3.1 + vec2<f32>(5.2, 1.3), 3);
        }
        // Night clouds stay dim and greyed, moonlit only at the rims.
        let night = 1.0 - cw.light.w;
        let grey = dot(col, vec3<f32>(0.3, 0.5, 0.2));
        col = mix(col, vec3<f32>(grey) * vec3<f32>(0.75, 0.8, 1.0), 0.5 * night) * mix(1.0, select(0.45, 0.30, vol && cw.weather.x > 2.5), night);
        col = mix(col, vec3<f32>(0.85, 0.88, 1.0), cw.weather.z * 0.7);
        // Moonlit silver lining (2026-12-10): night clouds were one flat slate. Thin rims and the flank toward the moon
        // pick up the moon's colour, the thick bellies stay dark, so the mass reads as lit volume against the stars.
        let moon_near = pow(max(dot(dir, normalize(l)), 0.0), 5.0);
        col += cw.light.rgb * night * (0.07 * (1.0 - thick) + 0.38 * moon_near * (1.0 - 0.45 * thick)) * (0.4 + 0.6 * lit);
    }

    if vol_l2 {
        // Silver lining: a thin edge between the viewer and the sun glows with the sun's own colour, tight and bright.
        let cs = max(dot(dir, normalize(l)), 0.0);
        let thin = 1.0 - smoothstep(0.05, 0.65, thick);
        col += cw.light.rgb * (pow(cs, 16.0) * 0.50 + pow(cs, 4.0) * 0.10) * thin * cw.light.w * (1.0 - 0.6 * (1.0 - smoothstep(0.04, 0.42, l.y)));
    }
    if painted {
        // Backlit cloud (2026-12-07): round a low sun the whole cloud glowed pale yellow, one flat blob. Seen against
        // the sun a thick core is in its own shade and only the thin rim is lit through.
        let near = pow(max(dot(dir, normalize(l)), 0.0), 3.0) * (1.0 - smoothstep(0.30, 0.70, l.y)) * cw.light.w;
        let g_core = dot(col, vec3<f32>(0.3, 0.5, 0.2));
        let shade = mix(col * 0.62, vec3<f32>(g_core) * vec3<f32>(0.60, 0.61, 0.74), 0.65); // a cool slate, not a brown
        col = mix(col, shade, near * thick * 0.7);
        col += cw.light.rgb * near * (1.0 - thick) * 0.22;
    }

    if vol_l2 {
        // LAB_LIGHT2, a composed dusk (the rater: "flat cut-outs", white rims): at a low sun the lit tops and thin edges take the
        // sun's gold-peach, the bellies a cool blue-violet, and nothing is allowed to reach white, so a cloud reads as a lit mass
        // with a shaded underside and no outline. Weighted by how low the sun is, so midday keeps the blue-grey bases.
        let dusk = (1.0 - smoothstep(0.04, 0.42, l.y)) * cw.light.w;
        let lum_d = dot(col, vec3<f32>(0.3, 0.5, 0.2));
        let lit_d = smoothstep(0.05, 1.0, lit) * 0.85;
        let gold_d = vec3<f32>(1.0, 0.68, 0.42) * (0.50 + 0.95 * lum_d);
        let belly_d = vec3<f32>(0.40, 0.36, 0.58) * (0.62 + 0.80 * lum_d);
        let tinted = mix(belly_d, gold_d, lit_d);
        col = mix(col, tinted, 0.70 * dusk);
        col = min(col, mix(vec3<f32>(1.2), vec3<f32>(1.0, 0.80, 0.62), dusk));
    }

    // Overcast lane: heavy cover drops the kernel texels (128 px, near-binary coverage, dark dense
    // cells: a black slab with stair-step edges) for one soft grey deck, the sky dome's own grey,
    // lighter to the horizon, with faint billows; fully opaque, so no gap opens under it.
    let heavy = select(0.0, smoothstep(0.55, 0.95, cover) * cw.deck.w, painted);
    if heavy > 0.0 {
        var deck = cw.deck.rgb * mix(1.06, 0.78, smoothstep(0.0, 0.6, dir.y));
        deck *= 0.93 + 0.14 * fbm(p * 0.7 + vec2<f32>(2.1, 8.4), 4);
        if cw.l2.w > 0.5 {
            // LAB_RAIN_SKY: a storm deck with structure. Big dark billowed masses with smaller ones riding them, ragged lighter
            // gaps between, a cool slate in the dark and a warmer grey on the thin edges; lighter toward the horizon only.
            let big = fbm(p * 0.28 + vec2<f32>(5.3, 1.7), 5);
            let mid = fbm(p * 0.95 + vec2<f32>(9.1, 3.3) + vec2<f32>(big, big) * 1.6, 4);
            let shape = smoothstep(0.34, 0.74, big * 0.62 + mid * 0.38);
            let dark = deck * vec3<f32>(0.62, 0.67, 0.78);
            let thin = deck * vec3<f32>(1.20, 1.16, 1.08);
            deck = mix(dark, thin, shape);
        }
        deck = mix(deck, vec3<f32>(0.85, 0.88, 1.0), cw.weather.z * 0.7);
        col = mix(col, deck, heavy);
    }

    let horizon = smoothstep(0.0, 0.10, dir.y);
    if vol {
        // Distance: toward the horizon the deck is far away, so it loses contrast and saturation into the haze and
        // thins out (it stood as crisp as the clouds overhead: no layering into depth).
        let far = 1.0 - smoothstep(0.04, 0.38, dir.y);
        let g_far = dot(col, vec3<f32>(0.3, 0.5, 0.2));
        let haze = mix(vec3<f32>(g_far), cw.deck.rgb, 0.5) * vec3<f32>(0.97, 1.0, 1.06);
        col = mix(col, haze, select(0.30, 0.55, cw.weather.x > 2.5) * far);
    }
    var a = body * a_rim * horizon * select(0.72 + 0.28 * thick, select(0.88 + 0.12 * thick, 0.66 + 0.34 * thick, vol_l2), vol && cw.weather.x > 2.5);
    if painted {
        // An overcast deck is opaque, a fair-weather one keeps its soft edges.
        a = body * a_rim * horizon * mix(select(0.72 + 0.28 * thick, select(0.88 + 0.12 * thick, 0.66 + 0.34 * thick, vol_l2), vol && cw.weather.x > 2.5), 1.0, cover);
        a = mix(a, a_rim * horizon, heavy);
    }
    if vol {
        // Thin high cirrus behind the cumulus (the flat field, stretched), so the sky is not emptier with the lane on.
        a *= 1.0 - 0.35 * (1.0 - smoothstep(0.04, 0.30, dir.y));
        let ca = cirrus * a_rim * horizon * (1.0 - heavy) * (1.0 - a);
        let ccol = mix(texel.rgb, vec3<f32>(1.0), 0.55) * mix(0.3, 1.0, cw.light.w);
        return vec4<f32>(sky_shoulder(col) * a + sky_shoulder(ccol) * ca, a + ca);
    }
    return vec4<f32>(sky_shoulder(col) * a, a);
}
