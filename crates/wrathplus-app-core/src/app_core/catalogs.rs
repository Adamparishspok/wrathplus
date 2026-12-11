//! The client's DBC tables the entity spawn and the UI both read, loaded once at boot; their
//! owners keep the loaders and re-export the types from their old paths.

use bevy::prelude::*;

/// `PetPersonality.dbc` and `PetLoyalty.dbc`, loaded once; without them happiness and loyalty
/// answer the bindings' failure forms.
#[derive(Resource)]
pub struct PetStatTables {
    pub personalities: wrathplus_formats::PetPersonalities,
    pub loyalty: wrathplus_formats::PetLoyaltyNames,
}

/// `CreatureFamily.dbc` (the word and icon) and `ItemPetFood.dbc` (the diet a family's food mask
/// names), apart from [`PetStatTables`] so each half degrades alone.
#[derive(Resource)]
pub struct PetFamilyTables {
    pub families: wrathplus_formats::CreatureFamilies,
    pub foods: wrathplus_formats::PetFoodNames,
}

/// `DurabilityCosts.dbc` and `DurabilityQuality.dbc`, the client's repair prices; absent, every
/// cost shows 0.
#[derive(Resource)]
pub struct RepairTables(pub wrathplus_formats::DurabilityTables);

/// `BankBagSlotPrices.dbc`, the client's own slot prices; absent, the purchase row shows 0 and
/// the server still charges its own price.
#[derive(Resource)]
pub struct BankPrices(pub wrathplus_formats::BankBagSlotPrices);

/// `StableSlotPrices.dbc`, the purchase row's prices; absent, the row quotes 0.
#[derive(Resource)]
pub struct StableSlotPrices(pub wrathplus_formats::StableSlotPrices);

/// `Item.dbc`, the client's record of every item entry: a creature's virtual items name only the
/// entry (`UNIT_VIRTUAL_ITEM_SLOT_ID`), so their display, sheath and class come from here. Absent,
/// creatures hold nothing.
#[derive(Resource)]
pub struct ItemRecords(pub wrathplus_formats::ItemRecordCatalog);

/// The race id to `UnitRace`'s display name and `raceFile` token (`"Scourge"`, `"NightElf"`); the
/// display name is also what `$R`/`$r` expand to. Build 12340's enUS `ChrRaces.dbc` rows 1-11,
/// its name and `clientFileString` columns; its gendered name columns are empty in enUS.
pub fn race_names(race: u8) -> Option<(&'static str, &'static str)> {
    Some(match race {
        1 => ("Haldfolk", "Human"),
        2 => ("Orc", "Orc"),
        3 => ("Dwarf", "Dwarf"),
        4 => ("Night Elf", "NightElf"),
        5 => ("Undead", "Scourge"),
        6 => ("Tauren", "Tauren"),
        7 => ("Gnome", "Gnome"),
        8 => ("Troll", "Troll"),
        9 => ("Goblin", "Goblin"),
        10 => ("Aurenai", "BloodElf"),
        11 => ("Draenei", "Draenei"),
        _ => return None,
    })
}

/// The loaded `ChrClasses.dbc` rows, `(id, display name, file name)`: our pack rewords the stock
/// names (class 2 is the Recruit, the others our path names), and every place that names a unit's
/// class by its byte reads these first. Set once at boot.
static CLASS_ROWS: std::sync::OnceLock<Vec<(u8, &'static str, &'static str)>> =
    std::sync::OnceLock::new();

/// Install the pack's class names (leaked: a handful of strings, once per process).
pub fn install_class_names(rows: Vec<(u32, String, String)>) {
    let rows = rows
        .into_iter()
        .filter_map(|(id, name, file)| {
            let leak = |s: String| -> &'static str { Box::leak(s.into_boxed_str()) };
            Some((u8::try_from(id).ok()?, leak(name), leak(file)))
        })
        .collect();
    let _ = CLASS_ROWS.set(rows);
}

/// The class id to `UnitClass`'s display name and uppercase `classFileName`: the pack's
/// `ChrClasses.dbc` row when it has one, else the stock table.
pub fn class_names(class: u8) -> Option<(&'static str, &'static str)> {
    if let Some(&(_, name, file)) = CLASS_ROWS
        .get()
        .and_then(|rows| rows.iter().find(|r| r.0 == class))
    {
        return Some((name, file));
    }
    Some(match class {
        1 => ("Warrior", "WARRIOR"),
        2 => ("Paladin", "PALADIN"),
        3 => ("Hunter", "HUNTER"),
        4 => ("Rogue", "ROGUE"),
        5 => ("Priest", "PRIEST"),
        6 => ("Death Knight", "DEATHKNIGHT"),
        7 => ("Shaman", "SHAMAN"),
        8 => ("Mage", "MAGE"),
        9 => ("Warlock", "WARLOCK"),
        11 => ("Druid", "DRUID"),
        _ => return None,
    })
}
