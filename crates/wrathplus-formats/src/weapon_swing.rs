//! `WeaponSwingSounds2.dbc`: the whoosh of a connecting melee swing. The reference loads it
//! (`0x45cb00`) into a six-slot cache (`0xb06bd4`) at `critical + swingType * 2`, and the play site
//! (`0x457f8d`) indexes it the same way; this catalog is that cache. `swingType` is the weapon's
//! `ItemSubClass.WeaponSwingSize`: 0 light, 1 medium, 2 heavy.

use anyhow::{Context, Result};
use wrathplus_dbc::{FieldType, Schema, SchemaField};

use crate::dbc::{parse, u32_at};
use crate::Chain;

/// The reference's `swingType` bound: the play site (`0x457f63`) and the loader both stop at 3.
const SWING_TYPES: usize = 3;

/// The six-slot swing-kit cache (`0xb06bd4`), indexed `critical + swingType*2`.
pub struct WeaponSwingCatalog {
    cache: [u32; SWING_TYPES * 2],
    /// Our own extension: rows with `SwingType = SUBCLASS_BASE + ItemSubClass` name a kit for that weapon
    /// type (`(subclass, critical)`), which wins over the weight kit. Stock data has none.
    by_subclass: std::collections::HashMap<(u32, bool), u32>,
    /// Our own ranged extension: `SwingType = RANGED_FIRE_BASE + subclass` (Critical 0 fire, 1 impact) and
    /// `RANGED_FLIGHT_BASE + subclass` (Critical 0, the projectile's whoosh) name the kits of a ranged weapon.
    ranged: std::collections::HashMap<(u32, RangedSound), u32>,
}

/// Which sound of a ranged shot.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum RangedSound {
    Fire,
    Impact,
    Flight,
}

pub const RANGED_FIRE_BASE: u32 = 128;
pub const RANGED_FLIGHT_BASE: u32 = 192;

/// `SwingType` at and above this is a per-weapon-subclass row (`SwingType - SUBCLASS_BASE` = subclass).
pub const SUBCLASS_BASE: u32 = 16;

impl WeaponSwingCatalog {
    /// The kit of a ranged weapon's shot, by its `ItemSubClass`; `None` for a type the data does not cover.
    pub fn ranged_kit(&self, subclass: u32, sound: RangedSound) -> Option<u32> {
        self.ranged.get(&(subclass, sound)).copied()
    }

    /// The kit for a swing by weapon: the subclass's own kit when the data has one, else the weight's.
    pub fn kit_for(&self, subclass: u32, swing_type: u32, critical: bool) -> Option<u32> {
        self.by_subclass
            .get(&(subclass, critical))
            .copied()
            .or_else(|| self.kit(swing_type, critical))
    }

    /// The kit for a swing; the reference plays nothing for `swingType >= 3`, never a light swing.
    pub fn kit(&self, swing_type: u32, critical: bool) -> Option<u32> {
        let slot = usize::try_from(swing_type).ok()?;
        if slot >= SWING_TYPES {
            return None;
        }
        let kit = self.cache[usize::from(critical) + slot * 2];
        (kit != 0).then_some(kit)
    }
}

fn schema() -> Schema {
    let mut s = Schema::new("WeaponSwingSounds2");
    for name in ["ID", "SwingType", "Critical", "SoundEntriesID"] {
        s.add_field(SchemaField::new(name, FieldType::UInt32));
    }
    s
}

/// Read `WeaponSwingSounds2.dbc` off the patch chain into the reference's cache shape.
pub fn load_weapon_swing_catalog(chain: &mut Chain) -> Result<WeaponSwingCatalog> {
    let bytes = chain
        .read_file("DBFilesClient\\WeaponSwingSounds2.dbc")
        .context("reading WeaponSwingSounds2.dbc")?;
    let rs = parse(&bytes, schema(), "WeaponSwingSounds2")?;
    let mut cache = [0u32; SWING_TYPES * 2];
    let mut by_subclass = std::collections::HashMap::new();
    let mut ranged = std::collections::HashMap::new();
    for r in rs.records() {
        let g = |i: usize| u32_at(r, i).unwrap_or(0);
        let (swing_type, critical) = (g(1), g(2));
        if (RANGED_FIRE_BASE..RANGED_FLIGHT_BASE + 64).contains(&swing_type) && critical < 2 && g(3) != 0 {
            let (sub, snd) = if swing_type >= RANGED_FLIGHT_BASE {
                (swing_type - RANGED_FLIGHT_BASE, RangedSound::Flight)
            } else {
                (swing_type - RANGED_FIRE_BASE, if critical == 0 { RangedSound::Fire } else { RangedSound::Impact })
            };
            ranged.insert((sub, snd), g(3));
            continue;
        }
        if (SUBCLASS_BASE..SUBCLASS_BASE + 64).contains(&swing_type) && critical < 2 && g(3) != 0 {
            by_subclass.insert((swing_type - SUBCLASS_BASE, critical != 0), g(3));
            continue;
        }
        // The reference loader's bounds: a row outside them is dropped, not clamped.
        if swing_type as usize >= SWING_TYPES || critical >= 2 {
            continue;
        }
        cache[(critical != 0) as usize + swing_type as usize * 2] = g(3);
    }
    Ok(WeaponSwingCatalog { cache, by_subclass, ranged })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn real_weapon_swing_sounds_decode() {
        let data = crate::wow_data_or_skip!();
        let mut chain = crate::open_chain(&data).expect("open chain");
        let cat = load_weapon_swing_catalog(&mut chain).expect("load weapon swing sounds");

        assert_eq!(cat.kit(0, false), Some(233), "LightWeaponNormal");
        assert_eq!(cat.kit(0, true), Some(234), "LightWeaponCritical");
        assert_eq!(cat.kit(1, false), Some(235), "MediumWeaponNormal");
        assert_eq!(cat.kit(1, true), Some(236), "MediumWeaponCritical");
        assert_eq!(cat.kit(2, false), Some(237), "HeavyWeaponNormal");
        assert_eq!(cat.kit(2, true), Some(238), "HeavyWeaponCritical");
    }

    #[test]
    fn a_weight_past_the_ceiling_is_silence_not_a_fallback() {
        let cat = WeaponSwingCatalog {
            cache: [233, 234, 235, 236, 237, 238],
            by_subclass: Default::default(),
            ranged: Default::default(),
        };
        assert_eq!(cat.kit(3, false), None);
        assert_eq!(cat.kit(u32::MAX, true), None);
        // A slot the file never filled reads as absent, not as kit 0.
        let sparse = WeaponSwingCatalog {
            cache: [233, 0, 0, 0, 0, 0],
            by_subclass: Default::default(),
            ranged: Default::default(),
        };
        assert_eq!(sparse.kit(0, false), Some(233));
        assert_eq!(sparse.kit(0, true), None);
    }
}
