//! Development live reload of our own client data tables (`LAB_LIVE_RELOAD=1`; off otherwise, so a
//! shipped client never polls a file).
//!
//! The packs are loose folders the chain reads from disk on every request, so a generator that
//! rewrites `DBFilesClient/<Table>.dbc` in a pack changes what the next read returns. The catalogs
//! below are read once at startup; this plugin polls the winning loose file of each table's inputs
//! twice a second and, when one changes, runs the same loader the startup runs and replaces the
//! resource (tools/install.py touches nothing else on the client side for these tables).
//!
//! Covered: creature displays (CreatureDisplayInfo, CreatureDisplayInfoExtra, CreatureModelData),
//! item displays and icons (ItemDisplayInfo), item glows (ItemVisuals, ItemVisualEffects) and spell
//! visuals (SpellVisual, SpellVisualKit). Entities already on screen keep the model they built;
//! anything that asks the catalog afterwards (a new spawn, a bag icon, a tooltip) sees the new rows.

use std::collections::HashMap;
use std::time::SystemTime;

use bevy::prelude::*;
use wrathplus_assets::{LockRecover, WorldAssets};

use super::item_glow::ItemGlows;
use super::{load_item_displays, Creatures, ItemDisplays};

/// Which resource a table feeds.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum Target {
    Creatures,
    ItemDisplays,
    ItemGlows,
    SpellVisuals,
}

const WATCHED: &[(&str, Target)] = &[
    ("DBFilesClient/CreatureDisplayInfo.dbc", Target::Creatures),
    ("DBFilesClient/CreatureDisplayInfoExtra.dbc", Target::Creatures),
    ("DBFilesClient/CreatureModelData.dbc", Target::Creatures),
    ("DBFilesClient/ItemDisplayInfo.dbc", Target::ItemDisplays),
    ("DBFilesClient/ItemVisuals.dbc", Target::ItemGlows),
    ("DBFilesClient/ItemVisualEffects.dbc", Target::ItemGlows),
    ("DBFilesClient/SpellVisual.dbc", Target::SpellVisuals),
    ("DBFilesClient/SpellVisualKit.dbc", Target::SpellVisuals),
];

pub(super) struct LiveDataPlugin;

impl Plugin for LiveDataPlugin {
    fn build(&self, app: &mut App) {
        if std::env::var_os("LAB_LIVE_RELOAD").is_none() {
            return;
        }
        info!("live reload: watching own data tables (LAB_LIVE_RELOAD)");
        app.add_systems(Update, poll_tables);
    }
}

#[derive(Default)]
struct Seen {
    /// Newest modification time per file, as last loaded (the first poll records, it does not reload).
    mtimes: HashMap<&'static str, SystemTime>,
    since_poll: f32,
}

fn poll_tables(
    time: Res<Time<Real>>,
    mut seen: Local<Seen>,
    assets: Option<Res<WorldAssets>>,
    mut commands: Commands,
) {
    seen.since_poll += time.delta_secs();
    if seen.since_poll < 0.5 {
        return;
    }
    seen.since_poll = 0.0;
    let Some(assets) = assets else { return };
    let mut chain = assets.chain.lock_recover();
    let mut dirty: Vec<Target> = Vec::new();
    for (name, target) in WATCHED {
        let Some(path) = chain.override_path(name) else {
            continue;
        };
        let Ok(mtime) = std::fs::metadata(path).and_then(|m| m.modified()) else {
            continue;
        };
        match seen.mtimes.insert(name, mtime) {
            Some(old) if old != mtime && !dirty.contains(target) => dirty.push(*target),
            _ => {}
        }
    }
    let mut spell_visuals = false;
    for target in dirty {
        match target {
            Target::Creatures => match wrathplus_formats::load_creature_catalog(&mut chain) {
                Ok(catalog) => {
                    info!(
                        "live reload: creature catalog {} display entries",
                        catalog.len()
                    );
                    commands.insert_resource(Creatures {
                        catalog,
                        models: HashMap::new(),
                    });
                }
                Err(e) => warn!("live reload: creature catalog kept, reload failed: {e:#}"),
            },
            Target::ItemDisplays => match load_item_displays(&mut chain) {
                Ok(catalog) => {
                    info!("live reload: item displays {} entries", catalog.len());
                    commands.insert_resource(ItemDisplays {
                        catalog,
                        models: HashMap::new(),
                    });
                }
                Err(e) => warn!("live reload: item displays kept, reload failed: {e:#}"),
            },
            Target::ItemGlows => match wrathplus_formats::load_item_visual_catalog(&mut chain) {
                Ok(visuals) => {
                    info!("live reload: item glows {} rows", visuals.len());
                    commands.insert_resource(ItemGlows::new(visuals));
                }
                Err(e) => warn!("live reload: item glows kept, reload failed: {e:#}"),
            },
            Target::SpellVisuals => spell_visuals = true,
        }
    }
    drop(chain);
    if spell_visuals {
        // `load_spell_visuals` is the startup system: run it once more; it takes the chain lock itself.
        commands.queue(|world: &mut World| {
            let id = world.register_system(crate::creature_anim::spell_visual::load_spell_visuals);
            let _ = world.run_system(id);
        });
    }
}
