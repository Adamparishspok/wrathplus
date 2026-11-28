//! The rider's seat on our own glTF mounts ([`crate::custom_gltf`]). A mount file with a `Saddle`
//! joint (the lab's `tools/mount_anims.py` puts one on the saddle's seat, parented to the spine bone
//! under it) seats the rider's hips joint on that joint every frame: the rider sits at that mount's
//! own saddle height and fore/aft place, and pitches and bobs with its spine through the gait.
//! Mount files are authored in hero model units, so a saddled mount draws at the rider's own render
//! scale (its display's `creatureModelScale` is left out) and the stirrups meet the hero's feet.

use bevy::prelude::*;

/// A joint's transform in its follower root's frame: the local transforms from `joint` up to (not
/// including) `root`, composed. `get` reads an entity's local transform and parent.
pub(crate) fn in_root(
    joint: Entity,
    root: Entity,
    get: impl Fn(Entity) -> Option<(Transform, Option<Entity>)>,
) -> Option<Transform> {
    let mut acc = Transform::IDENTITY;
    let mut e = joint;
    for _ in 0..64 {
        if e == root {
            return Some(acc);
        }
        let (tf, parent) = get(e)?;
        acc = tf.mul_transform(acc);
        e = parent?;
    }
    None
}

/// The rider follower's transform on a saddle. `mount` is the mount follower's transform this frame,
/// `saddle` the Saddle joint in the mount root's frame and `saddle_rest` its rotation there at rest,
/// `hips` the rider's hips joint in the rider root's frame, `base` the rider's unseated rotation and
/// `scale` its render scale; `lift` is the hips joint's height over the seat (rider model units).
pub(crate) fn seat(
    mount: &Transform,
    saddle: &Transform,
    saddle_rest: Quat,
    hips: Vec3,
    base: Quat,
    scale: f32,
    lift: f32,
) -> Transform {
    let at = mount.transform_point(saddle.translation);
    // The saddle's turn off its rest (the spine pitching through the gait), in world axes.
    let tilt = mount.rotation * saddle.rotation * saddle_rest.inverse() * mount.rotation.inverse();
    let rotation = tilt * base;
    let hips_at = at + tilt * Vec3::Y * (lift * scale);
    Transform {
        translation: hips_at - rotation * (hips * scale),
        rotation,
        scale: Vec3::splat(scale),
    }
}

/// An M2 rider's seat anchor translation, in its parent joint's frame (`joint`, that joint in world),
/// that puts the anchor's origin on `saddle` (world).
pub(crate) fn m2_seat(joint: &Transform, saddle: Vec3) -> Vec3 {
    joint.compute_affine().inverse().transform_point3(saddle)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn m2_anchor_lands_on_the_saddle() {
        let joint = Transform::from_xyz(3.0, 1.5, -2.0)
            .with_rotation(Quat::from_rotation_y(1.1) * Quat::from_rotation_x(0.2))
            .with_scale(Vec3::splat(0.6));
        let saddle = Vec3::new(3.4, 2.1, -1.7);
        let local = m2_seat(&joint, saddle);
        assert!((joint.transform_point(local) - saddle).length() < 1e-4);
    }

    #[test]
    fn hips_land_on_the_saddle() {
        let mount = Transform::from_xyz(10.0, 0.0, 5.0)
            .with_rotation(Quat::from_rotation_y(0.7))
            .with_scale(Vec3::splat(0.75));
        let saddle = Transform::from_xyz(0.0, 2.0, 0.2);
        let hips = Vec3::new(0.0, 1.3, -0.04);
        let base = Quat::from_rotation_y(0.7 + std::f32::consts::PI);
        let tf = seat(&mount, &saddle, Quat::IDENTITY, hips, base, 0.75, 0.35);
        let hips_world = tf.transform_point(hips);
        let want = mount.transform_point(saddle.translation) + Vec3::Y * 0.35 * 0.75;
        assert!(
            (hips_world - want).length() < 1e-4,
            "{hips_world} vs {want}"
        );
        assert!((tf.rotation.dot(base)).abs() > 0.9999);
    }

    #[test]
    fn rider_pitches_with_the_saddle() {
        let pitch = Quat::from_rotation_x(0.1);
        let saddle = Transform::from_xyz(0.0, 2.0, 0.0).with_rotation(pitch);
        let tf = seat(
            &Transform::IDENTITY,
            &saddle,
            Quat::IDENTITY,
            Vec3::Y,
            Quat::IDENTITY,
            1.0,
            0.0,
        );
        assert!(tf.rotation.angle_between(pitch) < 1e-4);
        assert!((tf.transform_point(Vec3::Y) - Vec3::new(0.0, 2.0, 0.0)).length() < 1e-4);
    }

    #[test]
    fn chain_composes_up_to_the_root() {
        let mut w = World::new();
        let root = w.spawn(Transform::from_xyz(100.0, 0.0, 0.0)).id();
        let a = w
            .spawn((Transform::from_xyz(0.0, 1.0, 0.0), ChildOf(root)))
            .id();
        let b = w
            .spawn((Transform::from_xyz(0.0, 0.5, 0.0), ChildOf(a)))
            .id();
        let get = |e: Entity| {
            let r = w.entity(e);
            Some((
                *r.get::<Transform>()?,
                r.get::<ChildOf>().map(|c| c.parent()),
            ))
        };
        let t = in_root(b, root, get).unwrap();
        assert!((t.translation - Vec3::new(0.0, 1.5, 0.0)).length() < 1e-6);
    }
}
