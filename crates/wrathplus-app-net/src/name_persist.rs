//! The creature-template half of [`crate::names::NameCache`], kept across sessions: WrathPlus's
//! `creaturecache.wdb`.
//!
//! The reference persists only `'WNPC'`; `'WNAM'` and `'WPNM'` (player and pet names) are built
//! with persistence off (`0x554cd0`) and cleared at world-session start
//! ([`NameCache::clear_world_session`]). A template entry keeps its meaning, while a player guid
//! or pet number can come to name another character or spawn.
//!
//! From `DBCache.cpp` (`0x554b00`-`0x5738c0`): the 20-byte header
//! `[FourCC | build 0x16f3 | locale | recordSize | version 1]` is compared by equality, with no
//! checksum or TTL, and a mismatch discards the file ([`NameCache::to_tsv`] writes ours).
//! Eviction is explicit only: a high-bit key in a response, or `SMSG_INVALIDATE_PLAYER` (`0x31C`).
//!
//! Deviation: the file is `wrathplus-config/cache/<realm>.tsv` through [`crate::local_state`], not
//! `WDB/` in the install, because the install is read-only; and it is per realm, because another
//! server may hold a different template under the same entry.

use std::path::PathBuf;

use bevy::prelude::*;

use crate::app_core::state::Roster;
use crate::names::NameCache;

/// Seconds between writes: answers arrive in bursts on zone-in, and a crash costs only re-asking.
const SAVE_DEBOUNCE: f32 = 10.0;

pub struct NamePersistPlugin;

impl Plugin for NamePersistPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<NameCacheFile>()
            .add_systems(Update, (load_name_cache, save_name_cache).chain());
        // The exit write catches the last burst, which the debounce would not.
        crate::shutdown::on_app_exit(app, save_on_exit.into_configs());
    }
}

/// Where this realm's cache lives and what we last wrote there.
#[derive(Resource, Default)]
pub(crate) struct NameCacheFile {
    /// The realm the loaded file belongs to; a change triggers a load.
    realm: Option<String>,
    path: Option<PathBuf>,
    /// [`NameCache::generation`] at the last write: the dirty bit, which ticks on an answer.
    saved_generation: u64,
    since_save: f32,
}

/// Loads the realm's cache the first frame its identity is known, and on a realm change.
fn load_name_cache(
    roster: Res<Roster>,
    mut file: ResMut<NameCacheFile>,
    names: Res<NameCache>,
) {
    let Some((realm, _)) = crate::app_core::state::identity(&roster) else {
        return;
    };
    if file.realm.as_deref() == Some(realm.as_str()) {
        return;
    }
    let path = crate::local_state::name_cache_path(&realm);
    file.realm = Some(realm.clone());
    file.saved_generation = names.generation();
    // Names come from the server DB, which can rename a template under the same entry; a
    // persisted copy would show the old name forever. So the cache is session-only: delete any
    // old file and leave `path` unset so nothing is written. Queries are cheap.
    if let Some(path) = path {
        discard_stale(&path);
    }
    file.path = None;
}

/// Removes a cache file left by an older build.
fn discard_stale(path: &std::path::Path) {
    if path.exists() {
        match std::fs::remove_file(path) {
            Ok(()) => debug!("names: removed stale cache {}", path.display()),
            Err(e) => warn!("names: cannot remove {}: {e}", path.display()),
        }
    }
}

/// Writes the cache when answers have landed and the debounce has elapsed.
fn save_name_cache(time: Res<Time>, mut file: ResMut<NameCacheFile>, names: Res<NameCache>) {
    file.since_save += time.delta_secs();
    if file.since_save < SAVE_DEBOUNCE {
        return;
    }
    file.since_save = 0.0;
    write_now(&mut file, &names);
}

/// The exit write, regardless of the debounce.
fn save_on_exit(mut file: ResMut<NameCacheFile>, names: Res<NameCache>) {
    write_now(&mut file, &names);
}

fn write_now(file: &mut NameCacheFile, names: &NameCache) {
    if names.generation() == file.saved_generation {
        return; // nothing landed since the last write
    }
    let (Some(path), Some(realm)) = (file.path.clone(), file.realm.clone()) else {
        return;
    };
    if let Some(dir) = path.parent() {
        if let Err(e) = std::fs::create_dir_all(dir) {
            warn!("names: cannot create {}: {e}", dir.display());
            return;
        }
    }
    match crate::local_state::write_atomic(&path, &names.to_tsv(&realm)) {
        Ok(()) => {
            file.saved_generation = names.generation();
            debug!("names: wrote {} records to {}", names.len(), path.display());
        }
        Err(e) => warn!("names: cannot write {}: {e}", path.display()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::local_state::test_env::{EnvGuard, ENV_LOCK};

    /// A roster with a pick in flight and no realm: [`crate::app_core::state::identity`] answers
    /// `("Realm", <name>)`.
    fn roster_with_pick(name: &str, guid: u64) -> Roster {
        Roster::with_pending_pick(
            vec![wrathplus_protocol::Character {
                guid,
                name: name.into(),
                race: 1,
                class: 1,
                gender: 0,
                skin: 0,
                face: 0,
                hair_style: 0,
                hair_color: 0,
                facial_hair: 0,
                level: 1,
                zone: 0,
                map: 0,
                position: wrathplus_protocol::wire::Vector3d {
                    x: 0.0,
                    y: 0.0,
                    z: 0.0,
                },
                flags: 0,
                customize_flags: 0,
                equipment: [wrathplus_protocol::CharEnumItem::default(); 19],
                pet_display_id: 0,
                pet_level: 0,
                pet_family: 0,
            }],
            guid,
        )
    }

    /// The load runs after the login's seed of our own name, the order that would lose it, which
    /// left `UnitName("player")` nil on the first login.
    #[test]
    fn a_stale_cache_file_is_deleted_not_loaded() {
        use wrathplus_protocol::guid;
        /// `counter | (entry << 24) | (high << 48)`, the server's composition.
        fn compose(high: u16, entry: u32, counter: u32) -> u64 {
            u64::from(counter) | (u64::from(entry) << 24) | (u64::from(high) << 48)
        }
        const CREATURE_ENTRY: u32 = 1234;
        const PET_NUMBER: u32 = 7;
        let me = compose(guid::HIGH_PLAYER, 0, 0x2A);
        let pet = compose(guid::HIGH_PET, PET_NUMBER, 9);
        let guard = compose(guid::HIGH_UNIT, CREATURE_ENTRY, 1);

        let _l = ENV_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let tmp = std::env::temp_dir().join(format!("wrathplus-namecache-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        let _capture = EnvGuard::unset("WOW_CAPTURE");
        let _home = EnvGuard::set("WRATHPLUS_HOME", tmp.to_str().expect("utf-8 temp path"));

        // A realm file with one creature template, written by the saver so the header matches.
        let mut on_disk = NameCache::default();
        on_disk.insert_creature(
            CREATURE_ENTRY,
            Some(crate::names::CreatureRecord {
                name: "Stormwind Guard".into(),
                subname: None,
                creature_type: 7,
                pet_family: 0,
                rank: 0,
                type_flags: 0,
                civilian: false,
                racial_leader: false,
                display_id: 0,
                modifiers: None,
            }),
        );
        let path = crate::local_state::name_cache_path("Realm").expect("a state folder");
        std::fs::create_dir_all(path.parent().expect("cache dir")).expect("cache dir");
        std::fs::write(&path, on_disk.to_tsv("Realm")).expect("write the realm cache");

        // The login has already seeded our own name and a pet's, as `net::session::connected` does.
        let mut names = NameCache::default();
        names.insert_player(me, "Nelprifour".into(), None);
        names.insert_pet(PET_NUMBER, "Fluffy".into());

        let mut app = App::new();
        app.insert_resource(roster_with_pick("Nelprifour", me))
            .insert_resource(names)
            .init_resource::<NameCacheFile>()
            .add_systems(Update, load_name_cache);
        app.update();

        let names = app.world().resource::<NameCache>();
        assert_eq!(
            names.peek(me),
            Some("Nelprifour"),
            "the login's seed of our own name must survive the disk load — losing it is the bug"
        );
        assert_eq!(
            names.peek(pet),
            Some("Fluffy"),
            "…and so must a pet name: the file carries neither, so neither is its to replace"
        );
        assert_eq!(
            names.peek(guard),
            None,
            "a persisted template must not outlive the server DB: a rename would never show"
        );
        assert!(!path.exists(), "the stale file is removed");

        let _ = std::fs::remove_dir_all(&tmp);
    }
}
