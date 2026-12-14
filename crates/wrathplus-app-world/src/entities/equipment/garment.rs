//! Worn garments as their own model files (`LAB_GARMENTS=<garments.json>`, else the `garments.json`
//! beside the `WRATHPLUS_OWN_GEAR` remap, as `gear_fit.json`; neither, nothing here runs). The lab's
//! `tools/armor_fit.py` writes the table and the files.
//!
//! A garment file is an M2 fitted to one body and carrying that body's bone list in the same order,
//! so its vertices index the wearer's bones directly. Its parts spawn as children of the wearer,
//! tagged with the wearer's rig-palette slot: the vertex stage skins them from the wearer's rows,
//! and no bones, joints or palette slot of their own exist. The table is ours, keyed by
//! `ItemDisplayInfo` id: `{"<display>": {"model": "Item\\Garment\\<stem>"}}`; the file is
//! `<stem>_<race><sex>.m2`, as a helm's.
//!
//! A garment whose bones differ from its wearer's (a body rebuilt since) is refused and logged: a
//! missing garment, never an exploded mesh. A gear change swaps in one run: the old parts stay
//! until every wanted garment has built.

use std::collections::HashMap;

use bevy::camera::visibility::NoFrustumCulling;
use bevy::mesh::MeshTag;
use bevy::prelude::*;
use wrathplus_protocol::EntityKind;
use wrathplus_world::model_fade::{join_unit_appear_fade, FadeSet, PartFade, UnitAppearFade};
use wrathplus_world::model_render::{ModelKind, ModelPart};

use super::super::{Creatures, DisplayModel, Equipment, ModelHandle};
use super::{helm_model, ItemDisplays, ItemModelKind};
use crate::app_core::session::ObjectStore;
use crate::net::NetEntity;

const GARMENTS_ENV: &str = "LAB_GARMENTS";

/// Display id to garment file stem; empty without the env file.
fn table() -> &'static HashMap<u32, String> {
    static TABLE: std::sync::OnceLock<HashMap<u32, String>> = std::sync::OnceLock::new();
    TABLE.get_or_init(|| {
        let path = std::env::var_os(GARMENTS_ENV).map(std::path::PathBuf::from).or_else(|| {
            std::env::var_os("WRATHPLUS_OWN_GEAR")
                .map(|p| std::path::Path::new(&p).with_file_name("garments.json"))
        });
        let Some(bytes) = path.and_then(|p| std::fs::read(p).ok()) else {
            return HashMap::new();
        };
        let Ok(serde_json::Value::Object(rows)) = serde_json::from_slice(&bytes) else {
            warn!("{GARMENTS_ENV}: not a JSON object, no garments");
            return HashMap::new();
        };
        rows.iter()
            .filter_map(|(k, v)| Some((k.parse().ok()?, v.get("model")?.as_str()?.to_owned())))
            .collect()
    })
}

/// The garments drawn on a unit: the (display, body) keys they were built from, and their parts.
#[derive(Component, Default)]
pub(in crate::entities) struct WornGarments {
    applied: Vec<(u32, ItemModelKind)>,
    parts: Vec<Entity>,
    /// The rig slot the parts were tagged with: a rebuilt body (mount, shapeshift, rig heal) has
    /// another, and its children, these parts among them, are gone.
    slot: u16,
}

/// One drawn garment batch.
#[derive(Component)]
pub(in crate::entities) struct GarmentPart;

/// Same bone count, parents and rest offsets: the garment's bone indices mean the wearer's rows.
fn same_bones(garment: &DisplayModel, wearer: &DisplayModel) -> bool {
    let (g, w) = (&garment.skeleton.joints, &wearer.skeleton.joints);
    g.len() == w.len()
        && g.iter().zip(w).all(|(a, b)| {
            a.parent == b.parent && a.local_translation.distance(b.local_translation) < 1e-4
        })
}

/// The garments of a preview figure (character select, the camp roster, the dressing room): every
/// garment the worn displays name is requested, and the keys of the ones to draw come back once
/// all of them have built; `None` while any still loads, so a dressed figure never pops in
/// piecewise. A failed file or one whose bones are not the body's is left out, as in the world.
pub(in crate::entities) fn preview_garments(
    held: &mut ItemDisplays,
    slots: &[u32],
    race: u8,
    sex: u8,
    body: &DisplayModel,
    asset_server: &AssetServer,
) -> Option<Vec<(u32, ItemModelKind)>> {
    if table().is_empty() {
        return Some(Vec::new());
    }
    let kind = ItemModelKind::Garment { race, sex: sex.min(1) };
    let mut out = Vec::new();
    let mut ready = true;
    for display in slots.iter().copied().filter(|d| table().contains_key(d)) {
        let key = (display, kind);
        if !held.models.contains_key(&key) {
            let file = helm_model(&table()[&display], race, sex.min(1));
            held.models.insert(
                key,
                DisplayModel {
                    handle: ModelHandle::M2(asset_server.load(wrathplus_assets::m2_url(&file))),
                    dir: "Item\\Garment".to_owned(),
                    ..super::super::empty_shell()
                },
            );
        }
        let dm = &held.models[&key];
        if matches!(&dm.handle, ModelHandle::M2(h) if asset_server.load_state(h).is_failed()) {
            continue;
        }
        if dm.parts.is_none() {
            ready = false;
        } else if same_bones(dm, body) {
            out.push(key);
        }
    }
    ready.then_some(out)
}

/// Load, then spawn or swap, each unit's garments.
#[allow(clippy::type_complexity)]
pub(in crate::entities) fn wear_garments(
    mut commands: Commands,
    units: Query<
        (
            Entity,
            &NetEntity,
            Option<&ObjectStore>,
            Option<&Equipment>,
            &wrathplus_world::rig_palette::RigSkin,
            Option<&WornGarments>,
            Option<&UnitAppearFade>,
        ),
        Without<wrathplus_world::model_fade::DespawnFade>,
    >,
    held: Option<ResMut<ItemDisplays>>,
    creatures: Option<Res<Creatures>>,
    asset_server: Res<AssetServer>,
    time: Res<Time>,
    alive: Query<(), With<GarmentPart>>,
    // Keyed by the wearer's body too: one odd body must not refuse a garment for every other.
    mut refused: Local<std::collections::HashSet<(u32, u32, ItemModelKind)>>,
) {
    if table().is_empty() {
        return;
    }
    let (Some(mut held), Some(creatures)) = (held, creatures) else {
        return;
    };
    let now = time.elapsed_secs();
    for (entity, net, store, equipment, skin, worn, unit_fade) in &units {
        let Some((body_id, body)) = net
            .display_id
            .and_then(|d| Some((d, creatures.models.get(&d)?)))
        else {
            continue;
        };
        // The worn display ids and the body they are fitted to, as the helm's resolve reads them.
        let (slots, race, sex): ([u32; 8], u8, u8) = match net.kind {
            EntityKind::Player => {
                let (Some(e), Some(s)) = (equipment, store) else {
                    continue;
                };
                (
                    e.bodyslots,
                    s.0.unit_race().unwrap_or(1),
                    s.0.unit_gender().unwrap_or(0).min(1),
                )
            }
            EntityKind::Unit => match body.npc_appearance.as_ref() {
                Some(npc) => (
                    std::array::from_fn(|i| npc.equipment[i + 2]),
                    npc.race,
                    npc.sex.min(1),
                ),
                None => continue,
            },
            _ => continue,
        };
        let kind = ItemModelKind::Garment { race, sex };
        let wanted: Vec<(u32, ItemModelKind)> = slots
            .iter()
            .filter(|d| table().contains_key(d))
            .map(|d| (*d, kind))
            .filter(|k| !refused.contains(&(body_id, k.0, k.1)))
            // A file that failed to load drops out, so the rest of the set still draws.
            .filter(|k| {
                !held.models.get(k).is_some_and(|dm| match &dm.handle {
                    ModelHandle::M2(h) => asset_server.load_state(h).is_failed(),
                    _ => false,
                })
            })
            .collect();
        // Up to date only while the parts still stand on this rig: a body rebuild despawns the
        // unit's children and allocates a new slot, and the garments must follow it.
        let standing = |w: &WornGarments| {
            w.slot == skin.slot && w.parts.iter().all(|p| alive.contains(*p))
        };
        if worn.map_or(wanted.is_empty(), |w| w.applied == wanted && standing(w)) {
            continue;
        }
        // Every wanted file requested, and nothing swapped until all of them have built.
        let mut ready = true;
        for key in &wanted {
            if !held.models.contains_key(key) {
                let dir = "Item\\Garment".to_owned();
                let file = helm_model(&table()[&key.0], race, sex);
                debug!("garment display {} → {file}", key.0);
                held.models.insert(
                    *key,
                    DisplayModel {
                        handle: ModelHandle::M2(asset_server.load(wrathplus_assets::m2_url(&file))),
                        dir,
                        ..super::super::empty_shell()
                    },
                );
            }
            ready &= held.models[key].parts.is_some();
        }
        if !ready {
            continue;
        }
        let mut stale = false;
        for key in &wanted {
            if !same_bones(&held.models[key], body) {
                warn!(
                    "garment display {} refused: its bones are not its wearer's (body rebuilt since?)",
                    key.0
                );
                refused.insert((body_id, key.0, key.1));
                stale = true;
            }
        }
        if stale {
            continue; // re-resolved next frame without the refused ones
        }
        // The swap, in one run: old parts out, new parts in.
        for old in worn.map(|w| w.parts.as_slice()).unwrap_or_default() {
            if alive.contains(*old) {
                commands.entity(*old).despawn();
            }
        }
        let joined = join_unit_appear_fade(unit_fade.copied());
        let mut parts = Vec::new();
        for key in &wanted {
            let dm = &held.models[key];
            for part in dm.parts.as_deref().unwrap_or_default() {
                let (None, Some(skinned)) = (&part.billboard, &part.skinned_mesh) else {
                    continue;
                };
                let set = FadeSet {
                    steady: &part.material,
                    blend: part.fade_blend.as_ref(),
                    bake_blend: part.material_interior_bake_blend.as_ref(),
                    zfill: part.zfill.as_ref(),
                };
                let effective = PartFade::resolve(joined, &set);
                let (init_mat, tag_alpha) = effective.seed(&set, now);
                let mut child = commands.spawn((
                    Mesh3d(skinned.clone()),
                    MeshMaterial3d(init_mat),
                    Transform::default(),
                    ChildOf(entity),
                    ModelPart {
                        kind: ModelKind::Creature,
                        blend: part.blend,
                    },
                    // The booths mirror a garment as they mirror a body part.
                    crate::portrait::PortraitPart {
                        static_mesh: part.mesh.clone(),
                        skinned_mesh: part.skinned_mesh.clone(),
                        material: part.material.clone(),
                    },
                    wrathplus_world::interact::PickMesh(part.geometry.clone()),
                    MeshTag::new(wrathplus_world::mesh_tag::spawn_tag(skin.slot, tag_alpha)),
                    wrathplus_world::rig_palette::RigPart(entity),
                    // Culled with the body: the root's election owns the view cull.
                    NoFrustumCulling,
                    GarmentPart,
                ));
                if let Some(aabb) = part.aabb {
                    child.insert(aabb);
                }
                if let Some(lit) = wrathplus_world::interior::part_interior_lit(
                    &part.material,
                    part.material_interior.as_ref(),
                    part.material_interior_bake.as_ref(),
                    body.bake_center_local,
                    entity,
                ) {
                    child.insert(lit);
                }
                effective.dress(&mut child, &set);
                parts.push(child.id());
            }
        }
        debug!(
            "garments: unit {entity} wears {:?} ({} parts)",
            wanted.iter().map(|k| k.0).collect::<Vec<_>>(),
            parts.len()
        );
        commands.entity(entity).insert(WornGarments {
            applied: wanted,
            parts,
            slot: skin.slot,
        });
    }
}
