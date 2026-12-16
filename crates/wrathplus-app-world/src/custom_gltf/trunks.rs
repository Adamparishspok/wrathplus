//! Tree trunks as walls: one cylinder round the trunk, nothing for canopy, low branches or bushes.
//!
//! The radius comes from `<layout dir>/tree_trunks.json` (the lab's `tools/tree_trunks.py`: radius per tree model at
//! scale 1, measured from the mesh), the same table the server collision build (`tools/zone_vmaps.py`) reads, so a
//! trunk blocks the same on both. Layout trees (`spawn_prop`) and streamed scatter trees (`scatter.rs`, near the
//! camera only) use it. A model not in the table keeps the layout's own radius (layout) or [`FALLBACK`] (scatter).

use std::collections::HashMap;
use std::sync::OnceLock;

use bevy::prelude::*;

use super::{Prop, PROPS_ENV};

#[derive(serde::Deserialize)]
struct Table {
    height: f32,
    #[serde(default = "fallback")]
    fallback: f32,
    models: HashMap<String, Entry>,
}

#[derive(serde::Deserialize)]
struct Entry {
    r: f32,
}

fn fallback() -> f32 {
    0.4
}

fn table() -> Option<&'static Table> {
    static T: OnceLock<Option<Table>> = OnceLock::new();
    T.get_or_init(|| {
        let path = std::env::var_os(PROPS_ENV).map(std::path::PathBuf::from)?.with_file_name("tree_trunks.json");
        let t = std::fs::read(&path)
            .ok()
            .and_then(|b| serde_json::from_slice::<Table>(&b).map_err(|e| error!("trunks: {path:?}: {e}")).ok());
        if let Some(t) = &t {
            info!("trunks: {} tree models, trunk height {} yd", t.models.len(), t.height);
        }
        t
    })
    .as_ref()
}

/// Trunk height (world yd, any scale): over a mounted player and a jump, never the canopy.
pub(super) fn height() -> f32 {
    table().map_or(6.0, |t| t.height)
}

/// A layout prop that is a tree for collision: kind tree, or the pines the layout dresses (tree_lod streams both).
pub(super) fn is_tree(p: &Prop) -> bool {
    p.kind == "tree" || (matches!(p.kind.as_str(), "dress" | "basedress" | "rimcliff") && p.model.contains("pine_"))
}

/// World trunk radius of a layout tree: the table's per-model radius times the instance scale. None: not a tree, or its
/// model has no table entry (tree_lod's L1 stand-in models have none: L0 owns the collider), or no table file.
pub(super) fn layout_radius(p: &Prop) -> Option<f32> {
    if !is_tree(p) {
        return None;
    }
    table()?.models.get(&p.model).map(|e| e.r * p.scale)
}

/// World trunk radius of a scatter tree model at `scale`.
pub(super) fn scatter_radius(model: &str, scale: f32) -> f32 {
    let t = table();
    t.and_then(|t| t.models.get(model).map(|e| e.r)).unwrap_or_else(|| t.map_or_else(fallback, |t| t.fallback)) * scale
}

/// Models that are never solid however a layout row sets `radius`: bushes, ferns, grass, reeds, flowers.
pub(super) fn never_blocks(p: &Prop) -> bool {
    p.kind == "bush" || ["bush", "fern", "grass", "reed", "flower"].iter().any(|s| p.model.contains(s))
}

/// A six-yard movement proxy around a thin pole must not push the camera into
/// the player's head. Keep ordinary walls on the default layer.
pub(super) fn cylinder_layers(p: &Prop) -> avian3d::prelude::CollisionLayers {
    if is_tree(p)
        // The square brazier is 1.6 yd high before scaling. Its movement
        // cylinder reaches 6 yd and catches the boom above the flame.
        || (p.model == "gen/instance/brazier.glb" && p.scale <= 1.0 && p.kind == "dress")
        || (p.radius < 0.35
            && matches!(
                p.model.as_str(),
                "gen/painting/lantern_post.glb" | "gen/props/banner.glb" | "gen/props/lamp.glb"
            ))
    {
        wrathplus_world::collision::walk_layers()
    } else {
        avian3d::prelude::CollisionLayers::default()
    }
}

/// Placed and scattered trunks use the same body-only layer. Divide out
/// the parent's uniform scale to keep the world radius and height unchanged.
pub(super) fn bundle(at: Vec3, r: f32, scale: f32) -> impl Bundle {
    use avian3d::prelude::*;
    let h = height();
    (
        RigidBody::Static,
        Collider::cylinder(r / scale, h / scale),
        Transform::from_translation(at + Vec3::Y * (h / 2.0 / scale)),
        wrathplus_world::collision::walk_layers(),
    )
}

/// Camera-only twin of [`bundle`]: the trunk and its root flare (a third wider) on the camera layer, so the
/// boom stops at bark instead of passing through it. The body keeps the plain trunk cylinder.
pub(super) fn camera_bundle(at: Vec3, r: f32, scale: f32) -> impl Bundle {
    use avian3d::prelude::*;
    let h = height();
    (
        RigidBody::Static,
        Collider::cylinder(r * 1.35 / scale, h / scale),
        Transform::from_translation(at + Vec3::Y * (h / 2.0 / scale)),
        wrathplus_world::collision::camera_layers(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use avian3d::prelude::{Collider, CollisionLayers, RigidBody};
    use wrathplus_world::collision::walk_layers;

    #[test]
    fn placed_and_scattered_trunks_keep_static_body_collision() {
        let mut world = World::new();
        for scale in [1.0, 1.72] {
            let tree = world.spawn(bundle(Vec3::ZERO, 0.51 * scale, scale));
            assert!(tree.contains::<Collider>());
            assert_eq!(tree.get::<RigidBody>(), Some(&RigidBody::Static));
            assert_eq!(tree.get::<CollisionLayers>(), Some(&walk_layers()));
        }
    }

    #[test]
    fn posts_and_fallback_trees_do_not_pull_in_the_camera_but_walls_do() {
        let mut p: Prop = serde_json::from_str(
            r#"{"kind":"dress","pos":[7.8,-5.2,20],"yaw":0,"scale":1.1,"radius":0.25}"#,
        )
        .unwrap();
        for model in [
            "gen/painting/lantern_post.glb",
            "gen/props/banner.glb",
            "gen/props/lamp.glb",
        ] {
            p.model = model.into();
            assert_eq!(cylinder_layers(&p), walk_layers());
        }
        p.model = "gen/instance/brazier.glb".into();
        p.radius = 0.4;
        p.scale = 0.9;
        assert_eq!(cylinder_layers(&p), walk_layers());
        p.scale = 1.5;
        assert_eq!(cylinder_layers(&p), CollisionLayers::default());
        p.model = "gen/props/lamp.glb".into();
        p.radius = 1.0;
        assert_eq!(cylinder_layers(&p), CollisionLayers::default());
        p.radius = 0.2;
        p.model = "fixtures/unknown-wall.glb".into();
        assert_eq!(cylinder_layers(&p), CollisionLayers::default());
        p.kind = "tree".into();
        assert_eq!(cylinder_layers(&p), walk_layers());
    }
}
