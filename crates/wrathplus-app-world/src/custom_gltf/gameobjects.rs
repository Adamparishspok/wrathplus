//! `WRATHPLUS_CUSTOM_GLTF_GO_DISPLAYS=<id>=<file>[@<scale>][+solid],...` dresses GameObjects as
//! `DISPLAYS_ENV` dresses units: every GameObject whose `GameObjectDisplayInfo` id is listed gets
//! that glTF (relative to the first file's folder) as a child, so it takes the object's position,
//! facing and scale and goes with it. A GameObject display id is its own namespace, apart from
//! creature displays. Give the object a display whose model draws nothing (an empty `ModelName`):
//! the glTF is then all there is, and its meshes are the object's pick geometry (`GoPickPart`), so
//! hovering and right-clicking it reach the object as a stock model would. `+solid` adds a static
//! convex-hull collider per mesh (a mailbox, an anvil); without it the body walks through (a portal).
//! A DOOR or BUTTON's glTF follows the object's state: shown (and solid, with `+solid`) while
//! READY (closed), hidden and passable once the server opens it, as a battleground gate does.

use bevy::gltf::GltfAssetLabel;
use bevy::prelude::*;
use bevy::world_serialization::WorldInstanceReady;

/// A walk-through art file at or above this render scale (`@k`, a banner totem at 3.5) is still too big for
/// the camera to sit inside: it gets a camera-only hull (the body passes, the boom stops).
pub(super) const CAMERA_HULL_SCALE: f32 = 2.0;

pub(super) const GO_DISPLAYS_ENV: &str = "WRATHPLUS_CUSTOM_GLTF_GO_DISPLAYS";

/// One `GO_DISPLAYS_ENV` entry as (display, file, scale, solid).
fn parse_entry(entry: &str) -> Option<(u32, &str, f32, bool)> {
    let (id, rest) = entry.split_once('=')?;
    let (rest, solid) = match rest.trim().strip_suffix("+solid") {
        Some(r) => (r, true),
        None => (rest.trim(), false),
    };
    let (file, k) = match rest.split_once('@') {
        Some((f, k)) => (f, k.trim().parse().ok()?),
        None => (rest, 1.0),
    };
    Some((id.trim().parse().ok()?, file.trim(), k, solid))
}

/// The `custom://` glTF, scale and solidity for a GameObject display.
fn go_source(display: u32) -> Option<(String, f32, bool)> {
    let list = std::env::var(GO_DISPLAYS_ENV).ok()?;
    list.split(',')
        .filter_map(parse_entry)
        .find(|e| e.0 == display)
        .map(|(_, file, k, solid)| (format!("custom://{file}"), k, solid))
}

/// On a dressed GameObject: the display its glTF child was made for.
#[derive(Component)]
pub(super) struct GoDressed(Option<u32>);

/// The glTF child of a dressed GameObject.
#[derive(Component)]
pub(super) struct GoArt;

pub(super) fn dress_gameobjects(
    mut commands: Commands,
    assets: Res<AssetServer>,
    layout: Option<Res<super::LoadedLayout>>,
    map: Option<Res<wrathplus_world::world_map::CurrentMap>>,
    gos: Query<(Entity, &crate::net::NetEntity, Option<&GoDressed>)>,
    art: Query<(Entity, &ChildOf), With<GoArt>>,
) {
    for (go, net, dressed) in &gos {
        if net.kind != wrathplus_protocol::EntityKind::GameObject {
            continue;
        }
        match dressed {
            Some(d) if d.0 == net.display_id => continue,
            // Its display changed: drop the old glTF, dress it again for the new one.
            Some(_) => {
                for (e, parent) in &art {
                    if parent.parent() == go {
                        commands.entity(e).despawn();
                    }
                }
            }
            None => {}
        }
        commands.entity(go).insert(GoDressed(net.display_id));
        let Some((src, k, solid)) = net.display_id.and_then(go_source) else {
            continue;
        };
        info!(
            "custom_gltf: dressing GameObject {go:?} (display {:?}) in {src} at x{k}{}",
            net.display_id,
            if solid { ", solid" } else { "" }
        );
        let mut e = commands.spawn((
            super::CustomModel,
            GoArt,
            WorldAssetRoot(assets.load(GltfAssetLabel::Scene(0).from_asset(src))),
            Transform::from_scale(Vec3::splat(k)),
            ChildOf(go),
        ));
        e.observe(super::make_unlit).observe(pickable);
        // Only opt in by display: a lantern mesh also dresses unlit objects.
        // The art owns the socket so replacement and despawn remove the fire.
        if let (Some(layout), Some(display)) = (&layout, net.display_id) {
            if let Some(def) = layout.0.flames.get(&format!("go:{display}")) {
                let outdoor = layout.0.outdoor(map.as_ref().map(|m| m.0));
                e.insert(super::flames::FlameSocket::new(def, outdoor));
            }
        }
        if solid {
            e.insert(avian3d::prelude::ColliderConstructorHierarchy::new(
                avian3d::prelude::ColliderConstructor::ConvexHullFromMesh,
            ))
            .observe(super::own_static_bodies);
        } else if camera_hull(k) {
            e.insert(avian3d::prelude::ColliderConstructorHierarchy::new(
                avian3d::prelude::ColliderConstructor::ConvexHullFromMesh,
            )
            .with_default_layers(wrathplus_world::collision::camera_layers()))
            .observe(super::own_static_bodies);
        }
    }
}

/// Whether a non-solid GameObject art of render scale `k` gets the camera-only hull.
fn camera_hull(k: f32) -> bool {
    k >= CAMERA_HULL_SCALE
}

/// Show a door's glTF only while it is closed: a static glTF cannot swing open as a door M2 does,
/// so an opened DOOR or BUTTON (`GO_STATE_ACTIVE`) hides it and disables its `+solid` colliders.
/// Other types keep their art in every state.
pub(super) fn door_art_follows_state(
    mut commands: Commands,
    gos: Query<&crate::app_core::session::ObjectStore, With<GoDressed>>,
    mut art: Query<(Entity, &ChildOf, &mut Visibility), With<GoArt>>,
    children: Query<&Children>,
    colliders: Query<Has<avian3d::prelude::ColliderDisabled>, With<avian3d::prelude::Collider>>,
) {
    for (e, parent, mut vis) in &mut art {
        let Ok(store) = gos.get(parent.parent()) else {
            continue;
        };
        let shown = art_shown(store.0.gameobject_type_id(), store.0.gameobject_state());
        let want = if shown { Visibility::Inherited } else { Visibility::Hidden };
        // A door that spawns open is hidden before its glTF and `+solid` colliders exist, so while
        // hidden keep disabling colliders that appear later; a shown door's colliders start enabled.
        if *vis == want && shown {
            continue;
        }
        vis.set_if_neq(want);
        for c in children.iter_descendants(e) {
            match colliders.get(c) {
                Ok(true) if shown => {
                    commands.entity(c).remove::<avian3d::prelude::ColliderDisabled>();
                }
                Ok(false) if !shown => {
                    commands.entity(c).insert(avian3d::prelude::ColliderDisabled);
                }
                _ => {}
            }
        }
    }
}

/// Whether a dressed GameObject's glTF is drawn: always, except a DOOR or BUTTON that is open.
fn art_shown(type_id: i32, wire_state: Option<u32>) -> bool {
    !crate::go_anim::collision_follows_state(type_id) || crate::go_anim::collider_is_solid(wire_state)
}

/// Make the glTF's meshes the GameObject's pick geometry: the hover pick casts against every
/// `GoPickPart` and walks the hit up to the object's guid, as it does a stock model's parts.
/// shortcut: each mesh picks by its bounding box (`PickBox`), not its triangles; build a `PickMesh`
/// from the glTF's vertices if a concave model ever needs a hole to click through.
fn pickable(
    ready: On<WorldInstanceReady>,
    children: Query<&Children>,
    meshes: Query<(), With<Mesh3d>>,
    mut commands: Commands,
) {
    let n = mark_pick_parts(ready.entity, &children, &meshes, &mut commands);
    info!("custom_gltf: GameObject glTF ready, {n} pick meshes");
}

/// Tag every mesh under `root` as a GameObject pick part; the count tagged.
fn mark_pick_parts(
    root: Entity,
    children: &Query<&Children>,
    meshes: &Query<(), With<Mesh3d>>,
    commands: &mut Commands,
) -> usize {
    let mut n = 0;
    for e in children.iter_descendants(root) {
        if meshes.contains(e) {
            commands.entity(e).insert((
                wrathplus_world::interact::GoPickPart,
                wrathplus_world::interact::PickBox,
            ));
            n += 1;
        }
    }
    n
}

#[cfg(test)]
mod tests {
    use super::{art_shown, camera_hull, mark_pick_parts, parse_entry};
    use bevy::prelude::*;
    use wrathplus_world::interact::{GoPickPart, PickBox};

    #[test]
    fn only_big_walk_through_art_gets_a_camera_hull() {
        assert!(camera_hull(3.5)); // banner totem
        assert!(!camera_hull(1.0) && !camera_hull(0.5)); // lamps, brambles, rails
    }

    /// The glTF's meshes, however deep, become pick parts of the GameObject; its bare nodes do not.
    /// The hover pick then walks a hit up `ChildOf` to the object (`target::hover_go_tests`).
    #[test]
    fn a_dressed_gameobjects_meshes_are_its_pick_parts() {
        let mut world = World::new();
        let go = world.spawn_empty().id();
        let art = world.spawn(ChildOf(go)).id();
        let node = world.spawn(ChildOf(art)).id();
        let mesh = world.spawn((ChildOf(node), Mesh3d(Handle::default()))).id();
        let n = world
            .run_system_cached_with(
                |In(root): In<Entity>,
                 children: Query<&Children>,
                 meshes: Query<(), With<Mesh3d>>,
                 mut commands: Commands| {
                    mark_pick_parts(root, &children, &meshes, &mut commands)
                },
                art,
            )
            .unwrap();
        world.flush();
        assert_eq!(n, 1);
        assert!(world.entity(mesh).contains::<GoPickPart>());
        assert!(world.entity(mesh).contains::<PickBox>());
        assert!(!world.entity(node).contains::<GoPickPart>());
    }

    #[test]
    fn entries_read_scale_and_solid() {
        assert_eq!(
            parse_entry("990800=gen/props/mailbox.glb+solid"),
            Some((990800, "gen/props/mailbox.glb", 1.0, true))
        );
        assert_eq!(
            parse_entry(" 990900 = gen/props/portal.glb@1.5"),
            Some((990900, "gen/props/portal.glb", 1.5, false))
        );
        assert_eq!(
            parse_entry("7=a.glb@2+solid"),
            Some((7, "a.glb", 2.0, true))
        );
        assert_eq!(parse_entry("x=a.glb"), None);
        assert_eq!(parse_entry("7=a.glb@k"), None);
    }

    #[test]
    fn a_door_gltf_hides_once_open() {
        assert!(art_shown(0, Some(1)), "a closed door shows its gate");
        assert!(!art_shown(0, Some(0)), "an open door hides it");
        assert!(!art_shown(0, None), "no wire state is ACTIVE, open");
        assert!(!art_shown(1, Some(0)), "a pressed button too");
        assert!(art_shown(24, Some(0)) && art_shown(5, None), "a flag stand or generic object keeps its art");
    }
}
