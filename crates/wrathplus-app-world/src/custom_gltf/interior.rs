//! Light inside walk-in buildings: only real, placed sources, counted and prioritised (2026-12-04, user: "the light in buildings
//! should not lit randomly, their light should come from fires and lanterns inside").
//!
//! The building glbs (tools/building/house.py) carry two KHR point lights: `hearth` (the fire in the chimney breast) and `room`
//! (a candle or lantern on the table). Before this they were always on, unmanaged, in every house at every hour. Now:
//! - `home` (layout prop, written by tools/painting_place.py): `false` = nobody home, both lights are out and the placement has no
//!   hearth flame either; absent or `true` = lit. Never a render-time random.
//! - hearth: burns whenever the house is home (day and night), with a slow flicker; room light (candle/lantern): the dusk ramp of
//!   the street lamps ([`super::flames::lamp_k`]), so it is lit at dusk and night, out by day.
//! - budget: a separate pool from the street lanterns. Only the [`INTERIOR_MAX`] nearest wanting lights within [`INTERIOR_RANGE`] yd
//!   of the camera are visible PointLights (the rest are hidden entities, zero cost: not extracted, not clustered), so interiors can
//!   never take a lantern's slot from `flames::MAX_LIGHTS` (24 within 60 yd); worst case at night is 24 + 8 shadowless point lights.
//! `WOW_BUILDING_LIGHT=old` skips all of this (the glb lights stay as loaded).

use bevy::light::PointLight;
use bevy::prelude::*;
use bevy::world_serialization::WorldInstanceReady;
use wrathplus_world::view::WorldCamera;

/// Real-light reach of an interior source, yd from the eye (nearer than the lantern pool's 60: a room light is small).
pub(super) const INTERIOR_RANGE: f32 = 48.0;
pub(super) const INTERIOR_MAX: usize = 8;
const HEARTH_LM: f32 = 42_000.0;
const HEARTH_RANGE: f32 = 12.0;
const ROOM_LM: f32 = 16_000.0;
const ROOM_RANGE: f32 = 9.0;

/// Placement data on a building root: somebody is home (lit) or not.
#[derive(Component, Clone, Copy)]
pub(super) struct HomeFlag(pub bool);

#[derive(Component)]
pub(super) struct InteriorLight {
    hearth: bool,
    home: bool,
    phase: f32,
}

/// Observer on every `building` prop: tag the glb's KHR point lights, set their real strength and range.
pub(super) fn tag_interior(
    ready: On<WorldInstanceReady>,
    children: Query<&Children>,
    homes: Query<&HomeFlag>,
    mut lights: Query<(&mut PointLight, Option<&Name>)>,
    mut commands: Commands,
) {
    if super::glass::building_light_old() {
        return;
    }
    let home = homes.get(ready.entity).map_or(true, |h| h.0);
    for e in children.iter_descendants(ready.entity) {
        let Ok((mut l, name)) = lights.get_mut(e) else { continue };
        let hearth = name.is_some_and(|n| n.as_str().contains("hearth"));
        let church_altar = name.is_some_and(|n| n.as_str().contains("altar") || n.as_str().contains("nave") || n.as_str().contains("porch"));
        l.shadow_maps_enabled = false;
        l.intensity = if hearth { HEARTH_LM } else { ROOM_LM };
        l.range = if hearth { HEARTH_RANGE } else { ROOM_RANGE };
        l.color = if hearth { Color::srgb(1.0, 0.62, 0.30) } else { Color::srgb(1.0, 0.78, 0.5) };
        commands.entity(e).insert((
            InteriorLight { hearth: hearth || church_altar, home, phase: (e.index_u32() % 97) as f32 * 0.37 },
            Visibility::Hidden,
        ));
    }
}

/// Four times a second: pick the pool and set intensities.
pub(super) fn tend_interior(
    time: Res<Time>,
    mut last: Local<f32>,
    camera: Query<&GlobalTransform, With<WorldCamera>>,
    lighting: Option<Res<wrathplus_world::lighting::WowLighting>>,
    painted: Option<Res<wrathplus_world::sky::PaintedSky>>,
    mut lights: Query<(Entity, &GlobalTransform, &InteriorLight, &mut PointLight, &mut Visibility)>,
) {
    let t = time.elapsed_secs();
    if t - *last < 0.1 {
        return;
    }
    *last = t;
    let Ok(cam) = camera.single() else { return };
    let eye = cam.translation();
    let lamp = lighting.as_ref().map_or(0.0, |l| super::flames::lamp_k(l.celestial_dir.y, super::glow::rain_dark(painted.as_deref())));
    let mut want: Vec<(f32, Entity)> = Vec::new();
    for (e, gt, il, _, _) in lights.iter() {
        let k = if il.hearth { 1.0 } else { lamp };
        let d = gt.translation().distance(eye);
        if il.home && k > 0.01 && d < INTERIOR_RANGE {
            want.push((d, e));
        }
    }
    want.sort_by(|a, b| a.0.total_cmp(&b.0));
    want.truncate(INTERIOR_MAX);
    for (e, _, il, mut pl, mut vis) in lights.iter_mut() {
        if want.iter().any(|w| w.1 == e) {
            let base = if il.hearth { HEARTH_LM } else { ROOM_LM };
            let k = if il.hearth { 1.0 } else { lamp };
            let fl = 1.0 + 0.12 * (t * 6.3 + il.phase).sin() * (t * 2.1 + il.phase * 1.7).sin() + 0.05 * (t * 13.0 + il.phase).sin();
            pl.intensity = base * k * if il.hearth { fl } else { 1.0 + 0.03 * fl };
            *vis = Visibility::Inherited;
        } else {
            *vis = Visibility::Hidden;
        }
    }
}
