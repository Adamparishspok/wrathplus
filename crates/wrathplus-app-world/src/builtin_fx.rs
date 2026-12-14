//! Bevy's built-in frame features, each behind an env switch (E1 stage 4).
//!
//! - `WOW_AA` = `smaa` (default: the existing SMAA High that rides with SSAO), `taa`
//!   (`TemporalAntiAliasing`, MSAA off), `fxaa`, or `off`.
//! - `WOW_CONTACT_SHADOWS=1` (default off): `ContactShadows` on the world camera and the sun
//!   flagged for them; terrain and model shaders multiply Bevy's `calculate_contact_shadow` into
//!   their own sun shadow.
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
        Some("taa") => Aa::Taa,
        Some("fxaa") => Aa::Fxaa,
        Some("off") => Aa::Off,
        _ => Aa::Smaa,
    }
}

fn contact_switch() -> bool {
    std::env::var("WOW_CONTACT_SHADOWS").is_ok_and(|v| v == "1")
}

pub fn plugin(app: &mut App) {
    let aa = aa_switch();
    let contact = contact_switch();
    if aa == Aa::Smaa && !contact {
        return; // the defaults: nothing to change
    }
    info!("builtin_fx: aa={aa:?} contact_shadows={contact}");
    app.add_systems(
        PostUpdate,
        (
            move |mut commands: Commands, cams: Query<Entity, Added<WorldCamera>>| {
                for cam in &cams {
                    let mut e = commands.entity(cam);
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
