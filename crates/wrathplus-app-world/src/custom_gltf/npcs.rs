//! `WRATHPLUS_CUSTOM_NPCS=<npcs.json>`: humanoid NPCs on our hero bodies. The file maps a creature
//! template entry to a race and gender (a body in the appearance catalog), the five appearance bytes
//! and gear entries (`gear.json` ids): `{"990840": {"race": 1, "gender": 0, "skin": 2, "face": 3,
//! "hair_style": 1, "hair_color": 4, "features": 0, "gear": [990102, 990108]}}`. A unit whose entry
//! is listed is dressed in that body (over its display, so NPCs sharing a display still differ),
//! wears the look, and wears the gear as a player does. Unset or an unlisted entry: nothing changes.
//! The body's `wow_model` flag is ignored (it only decides what a player keeps in the world).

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
}

fn table() -> &'static HashMap<u32, Npc> {
    static T: OnceLock<HashMap<u32, Npc>> = OnceLock::new();
    T.get_or_init(|| {
        let Ok(path) = std::env::var(ENV) else {
            return HashMap::new();
        };
        let read = std::fs::read_to_string(&path)
            .map_err(|e| e.to_string())
            .and_then(|s| serde_json::from_str::<HashMap<String, Npc>>(&s).map_err(|e| e.to_string()));
        match read {
            Ok(m) => m.into_iter().filter_map(|(k, v)| Some((k.parse().ok()?, v))).collect(),
            Err(e) => {
                bevy::log::warn!("custom_gltf: {ENV} {path}: {e}");
                HashMap::new()
            }
        }
    })
}

/// The listed NPC a unit is, from its `OBJECT_FIELD_ENTRY`.
pub fn of(store: Option<&ObjectStore>) -> Option<&'static Npc> {
    let t = table();
    if t.is_empty() {
        return None;
    }
    t.get(&store?.0.get(wrathplus_protocol::types::Field::ObjectEntry)?)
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
