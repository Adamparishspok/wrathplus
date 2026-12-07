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

/// The trunk collider bundle: a static cylinder of world radius `r` standing on `at` (local to its parent). `scale` is the
/// parent's uniform scale (a layout prop's; 1 for a free entity), divided out so the cylinder is `r` wide in the world.
/// `camera`: whether the camera sweep sees it too (layout trunks always did; scatter trunks are body-only, so a forest
/// never pulls the camera boom in).
pub(super) fn bundle(at: Vec3, r: f32, scale: f32, camera: bool) -> impl Bundle {
    use avian3d::prelude::*;
    let h = height();
    (
        RigidBody::Static,
        Collider::cylinder(r / scale, h / scale),
        Transform::from_translation(at + Vec3::Y * (h / 2.0 / scale)),
        if camera { CollisionLayers::default() } else { wrathplus_world::collision::walk_layers() },
    )
}
