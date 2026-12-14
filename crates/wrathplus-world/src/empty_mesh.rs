//! Dev probe (`WOW_EMPTY_MESH_LOG=1`): names every entity whose `Mesh3d` has no vertices.
//!
//! Bevy's mesh allocator cannot place an empty mesh. Bevy 0.19 logged that as a
//! `slab_allocator` "Use-after-free" error on upload; 0.20 logs "Mesh … contains no vertices"
//! without saying whose it is. This probe names the entity and its ancestors, so the system
//! that built the empty mesh can stop spawning it.

use bevy::prelude::*;

pub fn plugin(app: &mut App) {
    if std::env::var("WOW_EMPTY_MESH_LOG").is_ok_and(|v| v == "1") {
        app.add_systems(Last, report_empty_meshes);
    }
}

fn report_empty_meshes(world: &mut World, mut pending: Local<Vec<Entity>>) {
    let mut added = world.query_filtered::<Entity, Added<Mesh3d>>();
    let fresh: Vec<Entity> = added.iter(world).collect();
    pending.extend(fresh);
    let mut keep = Vec::new();
    for e in pending.drain(..) {
        let Some(handle) = world.get::<Mesh3d>(e).map(|m| m.0.clone()) else { continue };
        let Some(mesh) = world.resource::<Assets<Mesh>>().get(&handle) else {
            keep.push(e); // not loaded yet
            continue;
        };
        // A RENDER_WORLD-only mesh has handed its data to the render world; it cannot be counted.
        if !mesh.asset_usage.contains(bevy::asset::RenderAssetUsages::MAIN_WORLD)
            || mesh.count_vertices() != 0
        {
            continue;
        }
        let mut chain = Vec::new();
        let mut at = Some(e);
        while let Some(x) = at {
            let comps: Vec<String> = world.inspect_entity(x).map_or_else(
                |_| Vec::new(),
                |it| {
                    it.map(|(_, c)| c.name().shortname().to_string())
                        .filter(|n| !n.starts_with("Global") && !n.contains("Visibility") && n != "Transform")
                        .collect()
                },
            );
            chain.push(format!("{x}[{}]", comps.join(",")));
            at = world.get::<ChildOf>(x).map(ChildOf::parent);
        }
        warn!("empty mesh {:?} on {}", handle.id(), chain.join(" <- "));
    }
    *pending = keep;
}
