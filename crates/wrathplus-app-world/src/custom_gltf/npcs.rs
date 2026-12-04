//! `WRATHPLUS_CUSTOM_NPCS=<npcs.json>`: humanoid NPCs on our hero bodies. The file maps a creature
//! template entry to a race and gender (a body in the appearance catalog), the five appearance bytes
//! and gear entries (`gear.json` ids): `{"990840": {"race": 1, "gender": 0, "skin": 2, "face": 3,
//! "hair_style": 1, "hair_color": 4, "features": 0, "gear": [990102, 990108]}}`. A unit whose entry
//! is listed is dressed in that body (over its display, so NPCs sharing a display still differ),
//! wears the look, and wears the gear as a player does. Unset or an unlisted entry: nothing changes.
//! The body's `wow_model` flag is ignored (it only decides what a player keeps in the world).
//! `"spell_clips": {"990900": "LedgerSlam"}` plays the body's own clip while the NPC casts that spell (held for
//! the cast, once for an instant), over the driver's cast anim; a body without the clip keeps `Cast`. A spell with no
//! entry gets [`default_pick`] (class cast clip by school and kind), so any caster casts like a player.

use std::collections::HashMap;
use std::sync::OnceLock;

use crate::app_core::session::ObjectStore;
use crate::hero_look::Bytes;

const ENV: &str = "WRATHPLUS_CUSTOM_NPCS";

#[derive(serde::Deserialize, Debug)]
pub struct Npc {
    pub race: u8,
    pub gender: u8,
    #[serde(default)]
    pub skin: u8,
    #[serde(default)]
    pub face: u8,
    #[serde(default)]
    pub hair_style: u8,
    #[serde(default)]
    pub hair_color: u8,
    #[serde(default)]
    pub features: u8,
    #[serde(default)]
    pub gear: Vec<u32>,
    /// Spell id (as a JSON key) -> clip name in the body's glTF.
    #[serde(default)]
    spell_clips: HashMap<String, String>,
    /// `spell_clips` as clip picks, built once at load.
    #[serde(skip)]
    picks: HashMap<u32, super::Pick>,
}

fn table() -> &'static HashMap<u32, Npc> {
    static T: OnceLock<HashMap<u32, Npc>> = OnceLock::new();
    T.get_or_init(|| {
        let Ok(path) = std::env::var(ENV) else {
            return HashMap::new();
        };
        match std::fs::read_to_string(&path).map_err(|e| e.to_string()).and_then(|s| parse(&s)) {
            Ok(m) => m,
            Err(e) => {
                bevy::log::error!("DATA REJECTED: {path}: {e}");
                HashMap::new()
            }
        }
    })
}

/// The file's rows by entry, each with its `spell_clips` as picks. The table lives for the whole run, so each
/// pick is leaked once, like a `const` Pick.
fn parse(text: &str) -> Result<HashMap<u32, Npc>, String> {
    let rows = serde_json::from_str::<HashMap<String, Npc>>(text).map_err(|e| e.to_string())?;
    Ok(rows
        .into_iter()
        .filter_map(|(k, mut v)| {
            v.picks = v
                .spell_clips
                .iter()
                .filter_map(|(id, clip)| {
                    let name: &'static str = Box::leak(clip.clone().into_boxed_str());
                    let pick: super::Pick = Box::leak(Box::new([(name, false), ("Cast", false), ("Idle", true)]));
                    Some((id.parse().ok()?, pick))
                })
                .collect();
            Some((k.parse().ok()?, v))
        })
        .collect())
}

/// The listed NPC a unit is, from its `OBJECT_FIELD_ENTRY`.
pub fn of(store: Option<&ObjectStore>) -> Option<&'static Npc> {
    let t = table();
    if t.is_empty() {
        return None;
    }
    t.get(&store?.0.get(wrathplus_protocol::types::Field::ObjectEntry)?)
}

/// Whether the unit wears gear.json weapon gear (listed in `npcs.json`), the player path's source of `Wielded`.
pub fn gear(store: &ObjectStore) -> &'static [u32] {
    of(Some(store)).map_or(&[], |n| n.gear.as_slice())
}

/// gear.json's equipment slot for an item entry (15 main hand, 16 off hand, 17 ranged), read once from `WRATHPLUS_CUSTOM_GEAR`.
pub fn gear_slot(entry: u32) -> Option<u8> {
    #[derive(serde::Deserialize)]
    struct Item {
        slot: u8,
    }
    #[derive(serde::Deserialize)]
    struct File {
        items: HashMap<String, Item>,
    }
    static T: OnceLock<HashMap<u32, u8>> = OnceLock::new();
    T.get_or_init(|| {
        let file = std::env::var_os("WRATHPLUS_CUSTOM_GEAR").and_then(|p| std::fs::read(p).ok());
        let file = file.and_then(|b| serde_json::from_slice::<File>(&b).ok());
        file.map_or_else(HashMap::new, |f| {
            f.items.into_iter().filter_map(|(k, v)| Some((k.parse().ok()?, v.slot))).collect()
        })
    })
    .get(&entry)
    .copied()
}

/// The NPC's own clip pick for a spell it casts (`spell_clips`), if it lists one.
pub fn spell_pick(npc: &Npc, spell: u32) -> Option<super::Pick> {
    npc.picks.get(&spell).copied()
}

/// The default cast clip for a spell an NPC casts with no `spell_clips` entry, by its kind and school (the class clips
/// players cast with: bolts by school, heals, shouts). A body without the clip falls back to `Cast`. Physical damage
/// returns `None`: the driver's own swing or cast anim stays.
pub fn default_pick(d: &wrathplus_formats::SpellDisplay) -> Option<super::Pick> {
    macro_rules! p {
        ($n:literal) => {
            &[($n, false), ("Cast", false), ("Idle", true)]
        };
    }
    const HEAL: [u32; 3] = [10, 67, 136];
    let school = d.school_mask;
    let heal = d.effects.iter().any(|e| HEAL.contains(e));
    Some(match school.trailing_zeros() {
        _ if heal && school & 8 != 0 => p!("Druid_Heal"),
        _ if heal => p!("Priest_Heal"),
        1 => p!("Priest_Smite"),
        2 => p!("Warlock_Fire"),
        3 => p!("Shaman_Bolt"),
        4 | 6 => p!("Mage_Bolt"),
        5 => p!("Warlock_Bolt"),
        _ => return None,
    })
}

/// The hero look this NPC wears; `helm` hides the hair.
pub fn look(npc: &Npc, helm: bool) -> crate::hero_look::HeroLook {
    crate::hero_look::HeroLook {
        race: npc.race,
        gender: npc.gender,
        bytes: Bytes {
            skin: npc.skin,
            face: npc.face,
            hair_style: npc.hair_style,
            hair_color: npc.hair_color,
            features: npc.features,
        },
        helm,
        hair_tint: None,
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn default_pick_follows_school_and_kind() {
        let d = |mask: u32, effect: u32| wrathplus_formats::SpellDisplay {
            school_mask: mask,
            effects: [effect, 0, 0],
            ..Default::default()
        };
        assert_eq!(super::default_pick(&d(32, 2)).unwrap()[0].0, "Warlock_Bolt");
        assert_eq!(super::default_pick(&d(4, 2)).unwrap()[0].0, "Warlock_Fire");
        assert_eq!(super::default_pick(&d(2, 10)).unwrap()[0].0, "Priest_Heal");
        assert_eq!(super::default_pick(&d(8, 10)).unwrap()[0].0, "Druid_Heal");
        assert!(super::default_pick(&d(1, 2)).is_none(), "physical keeps the driver's anim");
    }

    #[test]
    fn spell_clips_become_picks_with_the_cast_fallback() {
        let t = super::parse(r#"{"990902": {"race": 30, "gender": 0, "spell_clips": {"990900": "LedgerSlam"}}, "990400": {"race": 1, "gender": 0}}"#).unwrap();
        let n = &t[&990902];
        assert_eq!(super::spell_pick(n, 990900).unwrap(), &[("LedgerSlam", false), ("Cast", false), ("Idle", true)]);
        assert!(super::spell_pick(n, 686).is_none());
        assert!(super::spell_pick(&t[&990400], 990900).is_none());
    }
}
