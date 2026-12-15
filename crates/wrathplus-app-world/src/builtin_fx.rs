//! Bevy's built-in frame features, each behind an env switch (E1 stage 4).
//!
//! - `WOW_AA` = `smaa` (default: the existing SMAA High that rides with SSAO), `taa`
//!   (`TemporalAntiAliasing`, MSAA off), `fxaa`, or `off`.
//! - `WOW_SHARPEN=<0..1>` (default off): `ContrastAdaptiveSharpening` on the world camera.
//! - `WOW_CONTACT_SHADOWS=1` (default off): `ContactShadows` on the world camera and the sun
//!   flagged for them; terrain and model shaders multiply Bevy's `calculate_contact_shadow` into
//!   their own sun shadow.
//!
//! - `WOW_PREPASS` = comma list of `depth`, `normal`, `motion` (default none): the bare prepasses
//!   on the world camera, with no feature reading them (E2 diagnosis).
//!
//! Read once when the world camera appears; a change needs a relaunch.

use bevy::anti_alias::fxaa::Fxaa;
use bevy::anti_alias::smaa::Smaa;
use bevy::anti_alias::taa::TemporalAntiAliasing;
use bevy::pbr::ContactShadows;
use bevy::prelude::*;
use bevy::render::view::Msaa;
use wrathplus_world::view::WorldCamera;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Aa {
    Smaa,
    Taa,
    Fxaa,
    Off,
}

fn aa_switch() -> Aa {
    match std::env::var("WOW_AA").ok().as_deref() {
        Some("smaa") => Aa::Smaa,
        Some("fxaa") => Aa::Fxaa,
        Some("off") => Aa::Off,
        _ => Aa::Taa, // the default since 2026-12-14 (owner: Bevy's own features on by default)
    }
}

fn prepass_switch() -> (bool, bool, bool) {
    let v = std::env::var("WOW_PREPASS").unwrap_or_default();
    let has = |k: &str| v.split(',').any(|p| p.trim() == k);
    (has("depth"), has("normal"), has("motion"))
}

fn contact_switch() -> bool {
    std::env::var("WOW_CONTACT_SHADOWS").as_deref() != Ok("0") // on by default since 2026-12-14
}

/// `WOW_SHARPEN=<0..1>` (default off): Bevy's contrast-adaptive sharpening on the world camera, the usual partner of
/// TAA's softness. 0.6 is Bevy's own default strength.
fn sharpen_switch() -> Option<f32> {
    // On by default at Bevy's own strength since 2026-12-14; `WOW_SHARPEN=0` turns it off.
    let v = std::env::var("WOW_SHARPEN").ok().and_then(|v| v.parse::<f32>().ok()).unwrap_or(0.6);
    (v > 0.0).then_some(v.min(1.0))
}

pub fn plugin(app: &mut App) {
    let sharpen = sharpen_switch();
    let aa = aa_switch();
    let contact = contact_switch();
    let (pre_depth, pre_normal, pre_motion) = prepass_switch();
    if aa == Aa::Smaa && !contact && sharpen.is_none() && !(pre_depth || pre_normal || pre_motion) {
        return; // the defaults: nothing to change
    }
    info!("builtin_fx: aa={aa:?} sharpen={sharpen:?} contact_shadows={contact} prepass depth={pre_depth} normal={pre_normal} motion={pre_motion}");
    app.add_systems(
        PostUpdate,
        (
            move |mut commands: Commands, cams: Query<Entity, Added<WorldCamera>>| {
                for cam in &cams {
                    let mut e = commands.entity(cam);
                    // Bevy's GPU occlusion culling (on by default; `WOW_OCCLUSION=0` off): meshes hidden behind what the
                    // depth prepass drew are not drawn again in the main pass. Needs the depth prepass, which TAA and
                    // contact shadows already bring.
                    if (aa == Aa::Taa || contact || pre_depth) && std::env::var("WOW_OCCLUSION").as_deref() != Ok("0") {
                        e.insert(bevy::render::occlusion_culling::OcclusionCulling);
                    }
                    if let Some(strength) = sharpen {
                        e.insert(bevy::anti_alias::contrast_adaptive_sharpening::ContrastAdaptiveSharpening {
                            enabled: true,
                            sharpening_strength: strength,
                            denoise: false,
                        });
                    }
                    match aa {
                        Aa::Smaa => {}
                        Aa::Taa => {
                            e.remove::<Smaa>().insert((Msaa::Off, TemporalAntiAliasing::default()));
                        }
                        Aa::Fxaa => {
                            e.remove::<Smaa>().insert(Fxaa::default());
                        }
                        Aa::Off => {
                            e.remove::<Smaa>();
                        }
                    }
                    if contact {
                        e.insert(ContactShadows::default());
                    }
                    if pre_depth {
                        e.insert(bevy::core_pipeline::prepass::DepthPrepass);
                    }
                    if pre_normal {
                        e.insert(bevy::core_pipeline::prepass::NormalPrepass);
                    }
                    if pre_motion {
                        e.insert(bevy::core_pipeline::prepass::MotionVectorPrepass);
                    }
                    // Any camera prepass brings the normal prepass: it is what routes our M2/WMO
                    // material onto its camera path (visible coverage, far wall, fades), not the
                    // shadow-caster rules its depth-only prepass shares with the sun's shadow map.
                    // `WOW_PREPASS=depth` alone (diagnosis) skips this.
                    if aa == Aa::Taa || contact || pre_normal {
                        e.insert(bevy::core_pipeline::prepass::NormalPrepass);
                    }
                }
            },
            move |mut suns: Query<&mut DirectionalLight, Added<DirectionalLight>>| {
                if contact {
                    for mut sun in &mut suns {
                        sun.contact_shadows_enabled = true;
                    }
                }
            },
        ),
    );
}
