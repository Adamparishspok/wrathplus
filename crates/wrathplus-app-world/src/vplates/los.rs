//! Plate occlusion. Deviation: build 12340 draws a plate whether or not its unit is visible ("no
//! occlusion", see the module notes), so plates of mobs behind a wall float over it. Here a plate
//! fades out while the segment camera to the unit's head point is blocked by the camera's world
//! (terrain, WMO camera faces, doodads, props: [`WorldCollision::ray_camera`]) and fades back in
//! when it clears. The target's plate never fades.
//!
//! Each plate re-tests about every [`RETEST_SECS`], each unit on its own phase so the rays spread
//! over frames; a plate seen for the first time tests at once, so it never pops in through a wall.
//! A camera that cannot see the player's own head (inside a rock, behind a wall the obstruction
//! fade is clearing) is not trusted: nothing fades while it holds. `WOW_PLATE_LOS=0` turns it off.
//!
//! [`WorldCollision::ray_camera`]: wrathplus_world::collision::WorldCollision::ray_camera

use bevy::ecs::entity::EntityHashMap;
use bevy::prelude::*;

/// The mean re-test period per plate (s).
pub(super) const RETEST_SECS: f32 = 0.2;
/// Alpha change per second while easing: a full fade takes 0.15 s.
const FADE_PER_SEC: f32 = 1.0 / 0.15;
/// At or below this alpha the plate is not drawn at all (it neither seats nor takes the mouse).
pub(super) const HIDDEN_ALPHA: f32 = 0.01;
/// The ray stops this short of the head point, so ground or a prop touching the head does not
/// count as a wall.
pub(super) const HEAD_MARGIN: f32 = 0.25;

/// The player's head height above its feet (yd) for the camera-trust ray.
pub(super) const SELF_HEAD: f32 = 1.6;

/// Whether occlusion runs: on unless `WOW_PLATE_LOS=0`.
pub(super) fn enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("WOW_PLATE_LOS").as_deref() != Ok("0"))
}

#[derive(Clone, Copy, Debug)]
struct Seen {
    blocked: bool,
    next_test: f32,
    alpha: f32,
    frame: u32,
}

/// Per-plate occlusion state, kept across frames by the plate driver.
#[derive(Default)]
pub(super) struct PlateLos {
    seen: EntityHashMap<Seen>,
    frame: u32,
}

/// This unit's re-test interval: [`RETEST_SECS`] scaled into 0.75..1.25 by a golden-ratio hash of
/// the entity index, so plates that appear together drift apart instead of testing on one frame.
fn interval(e: Entity) -> f32 {
    let phase = (e.index_u32() as f32 * 0.618_034).fract();
    RETEST_SECS * (0.75 + 0.5 * phase)
}

impl PlateLos {
    /// Start a frame; plates not passed to [`alpha`](Self::alpha) before [`end_frame`](Self::end_frame)
    /// forget their state.
    pub(super) fn begin_frame(&mut self) {
        self.frame = self.frame.wrapping_add(1);
    }

    /// Drop the state of every plate not seen this frame.
    pub(super) fn end_frame(&mut self) {
        let frame = self.frame;
        self.seen.retain(|_, s| s.frame == frame);
    }

    /// The plate's occlusion alpha in 0..=1 at time `now` (s), `dt` (s) after the last frame.
    /// `pinned` (the target) is always 1 and runs no test; otherwise `blocked` (the ray) runs only
    /// when the plate is new or its re-test is due.
    pub(super) fn alpha(
        &mut self,
        e: Entity,
        now: f32,
        dt: f32,
        pinned: bool,
        blocked: impl FnOnce() -> bool,
    ) -> f32 {
        let frame = self.frame;
        if pinned {
            // Re-test as soon as it stops being the target.
            self.seen.insert(
                e,
                Seen {
                    blocked: false,
                    next_test: now,
                    alpha: 1.0,
                    frame,
                },
            );
            return 1.0;
        }
        let Some(s) = self.seen.get_mut(&e) else {
            let blocked = blocked();
            let alpha = if blocked { 0.0 } else { 1.0 };
            self.seen.insert(
                e,
                Seen {
                    blocked,
                    next_test: now + interval(e),
                    alpha,
                    frame,
                },
            );
            return alpha;
        };
        s.frame = frame;
        if now >= s.next_test {
            s.blocked = blocked();
            s.next_test = now + interval(e);
        }
        let goal = if s.blocked { 0.0 } else { 1.0 };
        let step = FADE_PER_SEC * dt.max(0.0);
        s.alpha = if s.alpha < goal {
            (s.alpha + step).min(goal)
        } else {
            (s.alpha - step).max(goal)
        };
        s.alpha
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DT: f32 = 1.0 / 60.0;

    fn ent(i: u32) -> Entity {
        Entity::from_raw_u32(i).unwrap()
    }

    /// Run `frames` frames from `t0` with a fixed answer; returns (last alpha, tests run, end time).
    fn run(los: &mut PlateLos, e: Entity, t0: f32, frames: u32, wall: bool) -> (f32, u32, f32) {
        let (mut a, mut tests, mut t) = (0.0, 0, t0);
        for _ in 0..frames {
            t += DT;
            los.begin_frame();
            a = los.alpha(e, t, DT, false, || {
                tests += 1;
                wall
            });
            los.end_frame();
        }
        (a, tests, t)
    }

    #[test]
    fn a_new_plate_takes_its_answer_at_once() {
        let mut los = PlateLos::default();
        los.begin_frame();
        assert_eq!(los.alpha(ent(1), 0.0, DT, false, || true), 0.0);
        assert_eq!(los.alpha(ent(2), 0.0, DT, false, || false), 1.0);
    }

    #[test]
    fn the_ray_is_throttled_to_about_five_a_second() {
        let mut los = PlateLos::default();
        // One second at 60 fps: the first test, then one per 0.15..0.25 s.
        let (_, tests, _) = run(&mut los, ent(7), 0.0, 60, false);
        assert!((4..=8).contains(&tests), "{tests} tests in 1 s");
    }

    #[test]
    fn plates_that_appear_together_test_on_different_frames() {
        let next: Vec<f32> = (1..=8).map(|i| interval(ent(i))).collect();
        for (i, a) in next.iter().enumerate() {
            assert!((0.15..=0.25).contains(a));
            for b in &next[i + 1..] {
                assert!((a - b).abs() > 1e-3, "{next:?}");
            }
        }
    }

    #[test]
    fn a_wall_fades_the_plate_out_then_back_in() {
        let mut los = PlateLos::default();
        let e = ent(3);
        let (a, _, t) = run(&mut los, e, 0.0, 2, false);
        assert_eq!(a, 1.0);
        // The wall shows up at the next re-test, then the alpha eases rather than snapping.
        let (a, _, t) = run(&mut los, e, t, 18, true);
        assert!(a > 0.0 && a < 1.0, "mid-fade alpha {a}");
        let (a, _, t) = run(&mut los, e, t, 30, true);
        assert_eq!(a, 0.0);
        let (a, _, _) = run(&mut los, e, t, 40, false);
        assert_eq!(a, 1.0);
    }

    #[test]
    fn the_target_stays_visible_and_runs_no_ray() {
        let mut los = PlateLos::default();
        let e = ent(4);
        run(&mut los, e, 0.0, 30, true);
        los.begin_frame();
        assert_eq!(los.alpha(e, 1.0, DT, true, || panic!("pinned plate ran a ray")), 1.0);
        // Untargeted again: it re-tests on the next frame and starts fading from full.
        los.begin_frame();
        let a = los.alpha(e, 1.0 + DT, DT, false, || true);
        assert!(a < 1.0 && a > 0.8, "{a}");
    }

    #[test]
    fn a_plate_not_seen_for_a_frame_forgets_its_state() {
        let mut los = PlateLos::default();
        let e = ent(5);
        run(&mut los, e, 0.0, 5, true);
        los.begin_frame();
        los.end_frame();
        // Back with no wall: a new plate, so it shows at once.
        los.begin_frame();
        assert_eq!(los.alpha(e, 1.0, DT, false, || false), 1.0);
    }
}
