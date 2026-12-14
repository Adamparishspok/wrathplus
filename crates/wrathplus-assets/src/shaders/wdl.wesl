// WDL distant terrain: the coarse horizon hulls the reference draws past the detailed tiles,
// unlit, untextured, white vertex diffuse fogged with the scene's fog colour. The hull emitter
// `0x6bd780` sets its own fog pair, start 0 and end 1.0 (`0x6bd7ae`-`0x6bd7c8`), so beyond one
// yard the hull is the flat fog colour: a silhouette against the unfogged sky.
//
// The band is a backdrop, not the far half of a shared clip plane. The reference's far-band pass
// (`0x6841a0`, projection at `0x6842f2`) uses near `farclip - 33` (`[0x8101b0]`) and the depth
// range `[0.955, 0.96]` (`[0x80febc]` = 0.96, `[0x80fec4]` = 0.005): the band overlaps the detailed
// world by 33 yd, closing the seam, and stays behind all of it. On Bevy's infinite reverse-Z
// (depth = near / eye_z) that range becomes a clamp just below `near / farclip`, the farthest
// depth the detailed world keeps (it discards past the wall), still in front of the sky's 0.0.

/// How far the band reaches inside the far-clip wall: the reference's far-band near plane
/// `farclip - 33.0` (`[0x8101b0]`, about one WDL outer cell).
import bevy_pbr::render::mesh_functions;
import bevy_pbr::render::forward_io::Vertex;
import bevy_pbr::render::view_transformations::position_world_to_clip;
import bevy_pbr::render::view_transformations::view_z_to_depth_ndc;
import bevy_pbr::render::mesh_view_bindings::view;

const WDL_OVERLAP: f32 = 33.0;

/// Keeps the band strictly behind a world fragment exactly at the wall (`GreaterEqual` passes a
/// tie); multiplicative, so it never crosses zero into the sky.
const WDL_DEPTH_PUSH: f32 = 0.999;

// The shared global light (`lighting::global_light`), mirrored up to the rows WDL reads. Rows 4
// and 5 are the scene fog block, right by construction: the horizon band is never inside a WMO.
struct WowLight {
    _light_ambient: vec4<f32>, // 0
    _light_diffuse: vec4<f32>, // 1
    _light_sun: vec4<f32>,     // 2
    _light_spec: vec4<f32>,    // 3
    fog_color: vec4<f32>,      // 4 rgb = Light.dbc row 7 (gamma 0..1); w = enable (>0.5 ⇒ blend)
    fog_params: vec4<f32>,     // 5 xy = scene fog start/end (unread); w = farclip wall (0 = off)
    _rows_6_19: array<vec4<f32>, 14>,
    point_count: vec4<f32>,    // 20 y = the linear-HDR lane, z = the painted sky (`PaintedSky`)
};
@group(constants::MATERIAL_BIND_GROUP) @binding(90) var<storage, read> w: WowLight;

// The linear-HDR lane (`ModernLighting::linear_hdr`, row 20.y): the gamma result above decodes to
// linear light at the exit, so the frame holds linear values for the camera's Bevy tonemapper.
// Off (Classic and default Plus), the raw gamma bytes pass through untouched.
fn linear_frame_on() -> bool {
    return w.point_count.y > 0.5;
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

struct WdlVsOut {
    @builtin(position) clip_position: vec4<f32>,
    @location(0) world_position: vec4<f32>,
    @location(1) world_normal: vec3<f32>,
}

fn hash2(c: vec2<f32>) -> f32 {
    return fract(sin(dot(c, vec2<f32>(127.1, 311.7))) * 43758.5453);
}
// Value noise in [0, 1].
fn vnoise(x: vec2<f32>) -> f32 {
    let i = floor(x);
    let f = fract(x);
    let u = f * f * (3.0 - 2.0 * f);
    return mix(mix(hash2(i), hash2(i + vec2<f32>(1.0, 0.0)), u.x),
               mix(hash2(i + vec2<f32>(0.0, 1.0)), hash2(i + vec2<f32>(1.0, 1.0)), u.x), u.y);
}

struct WdlFsOut {
    @location(0) color: vec4<f32>,
    @builtin(frag_depth) depth: f32,
}

@vertex
fn vertex(in: Vertex) -> WdlVsOut {
    var out: WdlVsOut;
    let world_from_local = mesh_functions::get_world_from_local(in.instance_index);
    out.world_position =
        mesh_functions::mesh_position_local_to_world(world_from_local, vec4<f32>(in.position, 1.0));
    out.clip_position = position_world_to_clip(out.world_position.xyz);
    out.world_normal = mesh_functions::mesh_normal_local_to_world(in.normal, in.instance_index);
    return out;
}

@fragment
fn fragment(in: WdlVsOut) -> WdlFsOut {
    // Planar eye-z, not radial: the band's near plane is a projection plane.
    let eye_z = -(view.view_from_world * vec4<f32>(in.world_position.xyz, 1.0)).z;
    let farclip = w.fog_params.w;

    // The near plane is `farclip - 33`, not the wall: the overlap closes the coarse-vs-fine seam.
    if (farclip > 0.0 && eye_z < farclip - WDL_OVERLAP) {
        discard;
    }

    // White vertex diffuse under the hull's own fog pair, saturated beyond one yard: the flat fog
    // colour, never the scene fog distances. With fog off the reference shows the bare white hull.
    // Plus keeps this horizon endpoint fully fogged too: applying radial extinction to the
    // otherwise white hull would reveal a pale far-band seam behind the detailed world.
    var rgb = vec3<f32>(1.0);
    if (w.fog_color.w > 0.5) {
        rgb = w.fog_color.xyz;
    }
    // The painted sky (row 20.z): aerial perspective rather than a flat slab. The hull reads as pine
    // forest (a dark blue-green with per-tree stipple and wider patches, rock on the steep faces),
    // lit by the scene light on the smooth hull normal, then hazed by distance (darker and bluer
    // near, toward the fog colour far) with mist pooled low between the ridges.
    if (w.fog_color.w > 0.5 && w.point_count.z > 0.5) {
        let p = in.world_position.xyz;
        var n = vec3<f32>(0.0, 1.0, 0.0);
        if (dot(in.world_normal, in.world_normal) > 1e-6) {
            n = normalize(in.world_normal);
        }
        let up = clamp(n.y, 0.0, 1.0);
        let lit = max(dot(n, normalize(-w._light_sun.xyz)), 0.0);
        let trees = hash2(floor(p.xz / 7.0));
        let blotch = vnoise(p.xz / 90.0);
        var forest = mix(vec3<f32>(0.10, 0.17, 0.14), vec3<f32>(0.19, 0.25, 0.15), blotch);
        forest *= 0.78 + 0.44 * trees;
        let rock = vec3<f32>(0.34, 0.33, 0.33) * (0.85 + 0.3 * blotch);
        let albedo = mix(rock, forest, smoothstep(0.55, 0.85, up));
        var surf = albedo * (w._light_ambient.xyz + w._light_diffuse.xyz * lit);
        let eye_z = max(-(view.view_from_world * vec4<f32>(p, 1.0)).z, 0.0);
        let fc = select(800.0, farclip, farclip > 0.0);
        let far = smoothstep(fc * 0.9, fc * 4.0, eye_z);
        surf *= mix(vec3<f32>(0.80, 0.90, 1.08), vec3<f32>(1.0), far);
        // Hazed hard even at the near edge: past the far clip the hull is a backdrop silhouette, and a
        // dark forest band reads as a black slab against the dusk sky (hero shot F0). 0.90 at the near edge matches
        // the detailed terrain at the far clip (scene fog ~0.94 there), so no hard seam where the two meet (W2).
        rgb = mix(surf, w.fog_color.xyz, mix(0.90, 0.97, far));
        // Valley mist: dense at the hull's feet, gone 70 yd above the eye, broken into banks.
        let rise = p.y - view.world_position.y;
        let mist = (1.0 - smoothstep(-20.0, 70.0, rise)) * (0.55 + 0.45 * vnoise(p.xz / 260.0 + vec2<f32>(3.1, 7.7)));
        let mist_rgb = w.fog_color.xyz * 1.2 + vec3<f32>(0.03);
        rgb = mix(rgb, mist_rgb, clamp(mist * 0.75, 0.0, 1.0));
    }

    var out: WdlFsOut;
    // Raw gamma out; the frame decodes once, in the FFXGlow combine.
    out.color = vec4<f32>(frame_rgb(rgb), 1.0);
    // The depth clamp. `view_z_to_depth_ndc` takes view-space z, negative in front of the camera,
    // so the wall is at `-farclip`.
    var depth = in.clip_position.z;
    if (farclip > 0.0) {
        depth = min(depth, view_z_to_depth_ndc(-farclip) * WDL_DEPTH_PUSH);
    }
    out.depth = depth;
    return out;
}
