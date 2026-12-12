// FFXGlow, the reference's full-screen glow (`FFXGlow.bls`, `FFXGauss4.bls`):
//   blur = Gauss4(Gauss4(Box4(scene → ¼), horizontal), vertical)
//   out  = lerp(screen, blur, z) + w · blur²
// `w` is the zone's LightParams glow weight, `z` the drunk or underwater haze mix. Tap offsets
// count source texels from texel-centre UVs, with no half-texel shift. The math runs on gamma
// bytes, and every scene read clamps to 1.0 because the float target does not saturate.

#import bevy_core_pipeline::fullscreen_vertex_shader::FullscreenVertexOutput

@group(0) @binding(0) var in_tex: texture_2d<f32>;
@group(0) @binding(1) var in_samp: sampler;
// Combine-pass bindings, unbound in the downsample and blur passes.
@group(0) @binding(2) var blur_tex: texture_2d<f32>;
struct FfxCombine {
    // x = zone glow weight `w` (both combines), y = FFXDeath gate (1 while a ghost, no ramp),
    // z = haze mix, w = deband dither on.
    lane: vec4<f32>,
    // xy = the GlowWave phases `(t mod 3174)/3174` and `(t mod 2805)/2805`, t in ms; z = the tone stage's shade
    // saturation, w = tone stage on (>0.5; [`FfxTone`], lab LAB_LIGHT2, off by default).
    wave: vec4<f32>,
    // The world view's grade ([`FfxGrade`]): x brightness gain, y saturation, z warmth, w contrast;
    // identity (1, 1, 0, 1) elsewhere.
    grade: vec4<f32>,
    // The tone stage ([`FfxTone`]): x exposure (linear gain), y contrast (power about mid-grey), z shoulder (linear
    // level the highlight roll-off starts at), w split toning (cool shade, warm light). Read only when wave.w > 0.5.
    tone: vec4<f32>,
}
@group(0) @binding(3) var<uniform> ffx: FfxCombine;
// The 128×128 wave LUT and its repeat sampler: bound on every combine, sampled only underwater.
@group(0) @binding(4) var wave_tex: texture_2d<f32>;
@group(0) @binding(5) var wave_samp: sampler;



// Box4, full → ¼: four bilinear taps over a 4×4 footprint (`0xce89cc`), each clamped to 1.0 like
// the reference's byte target; an unclamped super-white would square into a hard glow disc.
@fragment
fn fs_downsample(in: FullscreenVertexOutput) -> @location(0) vec4<f32> {
    let texel = 1.0 / vec2<f32>(textureDimensions(in_tex));
    let one = vec4<f32>(1.0);
    return (min(textureSample(in_tex, in_samp, in.uv + vec2<f32>(-1.5, -1.5) * texel), one)
        + min(textureSample(in_tex, in_samp, in.uv + vec2<f32>(0.5, -1.5) * texel), one)
        + min(textureSample(in_tex, in_samp, in.uv + vec2<f32>(0.5, 0.5) * texel), one)
        + min(textureSample(in_tex, in_samp, in.uv + vec2<f32>(-1.5, 0.5) * texel), one))
        * 0.25;
}

// Gauss4: taps at ±0.5 and ±2.5 source texels (0x6cad10), weights from FFXGauss4.bls.
fn gauss4(uv: vec2<f32>, axis: vec2<f32>) -> vec4<f32> {
    let texel = axis / vec2<f32>(textureDimensions(in_tex));
    return textureSample(in_tex, in_samp, uv - 2.5 * texel) * 0.125
        + textureSample(in_tex, in_samp, uv - 0.5 * texel) * 0.375
        + textureSample(in_tex, in_samp, uv + 0.5 * texel) * 0.375
        + textureSample(in_tex, in_samp, uv + 2.5 * texel) * 0.125;
}

@fragment
fn fs_gauss_h(in: FullscreenVertexOutput) -> @location(0) vec4<f32> {
    return gauss4(in.uv, vec2<f32>(1.0, 0.0));
}

@fragment
fn fs_gauss_v(in: FullscreenVertexOutput) -> @location(0) vec4<f32> {
    return gauss4(in.uv, vec2<f32>(0.0, 1.0));
}

fn srgb_to_linear(c: vec3<f32>) -> vec3<f32> {
    let lo = c / 12.92;
    let hi = pow((c + vec3<f32>(0.055)) / 1.055, vec3<f32>(2.4));
    return select(hi, lo, c <= vec3<f32>(0.04045));
}

// Deviation, opt-in (`WOW_DITHER=1`): a dither against banding, which the reference's 8-bit
// framebuffer lacks. The hash is Bevy's `screen_space_dither`, copied here because Bevy applies
// it only in the tonemapping pass that `Tonemapping::None` skips.
fn screen_space_dither(frag_coord: vec2<f32>) -> vec3<f32> {
    var dither = vec3<f32>(dot(vec2<f32>(171.0, 231.0), frag_coord)).xxx;
    dither = fract(dither.rgb / vec3<f32>(103.0, 71.0, 97.0));
    return (dither - vec3<f32>(0.5)) / 255.0;
}

// The combine's exit: dither in gamma space, where the present-encode rounds, then the frame's
// one decode, which the sRGB present-encode reverses byte-exactly; none under `GAMMA_OUT`.
fn combine_out(outg: vec3<f32>, alpha: f32, frag_coord: vec2<f32>) -> vec4<f32> {
    let dithered = clamp(
        outg + screen_space_dither(frag_coord) * step(0.5, ffx.lane.w),
        vec3<f32>(0.0),
        vec3<f32>(1.0),
    );
#ifdef GAMMA_OUT
    // The UI camera's ground pass stores premultiplied bytes like `ui_quad.wgsl`; the lane decodes.
    return vec4<f32>(dithered * alpha, alpha);
#else
    return vec4<f32>(srgb_to_linear(dithered), alpha);
#endif
}

// Both combines, at the plain or the warped UV; `frag_coord` stays unwarped for the dither.
fn combine_body(uv: vec2<f32>, frag_coord: vec2<f32>) -> vec4<f32> {
    let scene = textureSample(in_tex, in_samp, uv);
    // Clamped like the downsample taps: the screen term must saturate before the glow add.
    // Over-range colour keeps its hue (render lane round 2; PS16 dungeon: "blue brazier light clips to near-white on the wall"): a
    // channel-wise clamp turns (0.5, 0.9, 2.6) into white; scaled by its largest channel it stays blue. Mostly (70%), so a truly
    // white light still goes white, and every value at or under 1.0 is untouched.
    let m0 = max(scene.r, max(scene.g, scene.b));
    let kept = scene.rgb / max(m0, 1.0);
    let sg = clamp(mix(scene.rgb, kept, 0.7 * step(1.0, m0)), vec3<f32>(0.0), vec3<f32>(1.0));
    let bg = max(textureSample(blur_tex, in_samp, uv).rgb, vec3<f32>(0.0));
    // Scene alpha passes through; only the transparent-clear create booth reads it.
    if ffx.lane.y > 0.0 {
        // FFXDeath replaces the glow while a ghost, unhazed (one pass slot, `[0xce8bb4]`). The
        // 0.144 blue weight is as shipped; the tint is packed at `0x6cb930`.
        let glowed = sg + ffx.lane.x * bg * bg;
        let luma = clamp(dot(glowed, vec3<f32>(0.299, 0.587, 0.144)), 0.0, 1.0);
        let p = clamp(4.0 * luma * (1.0 - luma), 0.0, 1.0);
        let ghost_tint = vec3<f32>(83.0, 147.0, 168.0) / 255.0; // 0x5393A8
        let outg = min(vec3<f32>(luma) + ghost_tint * p, vec3<f32>(1.0));
        return combine_out(outg, scene.a, frag_coord);
    }
    // The haze fades toward the blur before the glow add; z is the larger of the drunk fraction
    // and 84/255 while submerged.
    let hazed = mix(sg, min(bg, vec3<f32>(1.0)), ffx.lane.z);
    // The zone glow adds w*bg^2: on a big bright area (sky, clouds, pale horizon) that clipped it to 255, so it is damped
    // where the BLUR is bright (small lights such as windows and lanterns blur dark and keep it) and a hue-preserving
    // shoulder holds wide highlights near 0.8.
    let wide = smoothstep(0.5, 0.85, max(bg.r, max(bg.g, bg.b)));
    var sum = hazed + ffx.lane.x * bg * bg * (1.0 - 0.85 * wide);
    let m = max(sum.r, max(sum.g, sum.b));
    let mo = select(m, 0.62 + (m - 0.62) * 0.5, m > 0.62);
    sum = mix(sum, sum * (mo / max(m, 0.0001)), wide);
    var outg = min(sum, vec3<f32>(1.0));
    if ffx.wave.w > 0.5 {
        outg = light2_tone(outg);
    }
    return combine_out(graded(outg), scene.a, frag_coord);
}

// The tone stage (LAB_LIGHT2, opt-in; wave.w = 0 skips it, so the default frame is untouched). The frame holds gamma
// bytes; this decodes to linear light, sets exposure and a filmic contrast on luminance about mid-grey (colour ratios
// kept, so hue holds), rolls highlights off above the shoulder toward 1 with a little film-like desaturation, tones the
// shade cool and the light warm, and lifts saturation in the shade (the sky-lit side keeps its colour), then re-encodes.
fn light2_tone(c: vec3<f32>) -> vec3<f32> {
    let w = vec3<f32>(0.2126, 0.7152, 0.0722);
    let lin = srgb_to_linear(c);
    let y = max(dot(lin, w), 1e-5);
    let pivot = 0.18;
    let yc = pivot * pow(ffx.tone.x * y / pivot, ffx.tone.y);
    let k = clamp(ffx.tone.z, 0.05, 0.95);
    let ys = select(yc, k + (1.0 - k) * (1.0 - exp(-(yc - k) / (1.0 - k))), yc > k);
    var o = lin * (ys / y);
    let t = clamp(log2(max(ys, 1e-5) / pivot) / 6.0 + 0.5, 0.0, 1.0); // 0 deep shade, 0.5 mid-grey, 1 highlight
    let shade = (1.0 - t) * (1.0 - t);
    let light = t * t;
    o = o * (vec3<f32>(1.0) + ffx.tone.w * (shade * vec3<f32>(-0.10, -0.02, 0.14) + light * vec3<f32>(0.06, 0.01, -0.07)));
    var yo = dot(o, w);
    o = vec3<f32>(yo) + (o - vec3<f32>(yo)) * (1.0 + ffx.wave.z * shade);
    let hd = clamp((yc - k) / (1.5 - k), 0.0, 1.0);
    yo = dot(o, w);
    o = o + (vec3<f32>(yo) - o) * (0.5 * hd);
    o = max(o, vec3<f32>(0.0));
    let m = max(o.r, max(o.g, o.b));
    o = o / max(m, 1.0);
    // Back to gamma bytes (the combine's exit decodes once).
    return select(1.055 * pow(o, vec3<f32>(1.0 / 2.4)) - vec3<f32>(0.055), o * 12.92, o <= vec3<f32>(0.0031308));
}

// The live grade on gamma bytes: gain, saturation about Rec.601 luma, warmth (red up, blue down),
// contrast about mid-grey. Identity at (1, 1, 0, 1).
fn graded(c: vec3<f32>) -> vec3<f32> {
    let g = ffx.grade;
    var o = c * g.x;
    // Day look (the lab sets brightness below 1 by day; identity leaves all of this off): a highlight shoulder so the
    // sky stops clipping, cyan taken out of the sky and water, and a small shadow lift (fill).
    let a = clamp((1.0 - g.x) * 10.0, 0.0, 1.0);
    o = o - a * 0.7 * max(o - vec3<f32>(0.6), vec3<f32>(0.0));
    let lc = dot(o, vec3<f32>(0.299, 0.587, 0.114));
    o = mix(o, vec3<f32>(lc), a * min(1.0 * clamp(min(o.g, o.b) - o.r, 0.0, 1.0), 0.22));
    o = o + a * 0.03 * (vec3<f32>(1.0) - o) * (vec3<f32>(1.0) - o);
    let l = dot(o, vec3<f32>(0.299, 0.587, 0.114));
    o = mix(vec3<f32>(l), o, g.y);
    o = o * vec3<f32>(1.0 + g.z, 1.0, 1.0 - g.z);
    o = (o - vec3<f32>(0.5)) * g.w + vec3<f32>(0.5);
    return clamp(o, vec3<f32>(0.0), vec3<f32>(1.0));
}

@fragment
fn fs_combine(in: FullscreenVertexOutput) -> @location(0) vec4<f32> {
    return combine_body(in.uv, in.position.xy);
}

// FFXGlowWave, the warp the reference runs instead of FFXGlow while the eye is in any liquid
// (`0x6cc630`, `0x6cb310`): the same combine, both texcoords displaced by a 128×128 sine LUT. The
// reference's per-vertex wave texcoord (`0x7bca80`) is affine in the screen UV, so per fragment
// is exact: uv' = uv · R(10°) · S(W/128, 0.88·H/128) · T(p1, p2), fixed to screen pixels.
const WAVE_ROT_RAD: f32 = 0.174532925; // 10°, the reference's rotation row
const WAVE_LUT_EDGE: f32 = 128.0; // the LUT is 128×128 texels ([0xce89a0])
const WAVE_V_SCALE: f32 = 0.88; // [0xce89c0]: the v axis only; u's scale is 1.0
const WAVE_AMPLITUDE_PX: f32 = 3.0; // full-res pixels, both samples

// The warp's screen-UV offset in UV units; `screen` is the full-res scene size in pixels.
fn wave_offset(uv: vec2<f32>, screen: vec2<f32>) -> vec2<f32> {
    let c = cos(WAVE_ROT_RAD);
    let s = sin(WAVE_ROT_RAD);
    let scale = vec2<f32>(screen.x, WAVE_V_SCALE * screen.y) / WAVE_LUT_EDGE;
    let tex = vec2<f32>(c * uv.x - s * uv.y, s * uv.x + c * uv.y) * scale + ffx.wave.xy;
    // Sampled, not evaluated: the reference's sine is a filtered LUT. The sampler must repeat,
    // as the texcoord spans about 10 cycles; the unbias matches the shipped ps_2_0 shader.
    let d = (textureSample(wave_tex, wave_samp, tex).rg - vec2<f32>(0.5)) * 2.0;
    return d * WAVE_AMPLITUDE_PX / screen;
}

@fragment
fn fs_combine_wave(in: FullscreenVertexOutput) -> @location(0) vec4<f32> {
    let screen = vec2<f32>(textureDimensions(in_tex));
    return combine_body(in.uv + wave_offset(in.uv, screen), in.position.xy);
}
