use super::*;

fn char_sections_fixture(profile: &DataProfile, flags: u32) -> wrathplus_dbc::RecordSet {
    let mut fields = [0u32; 10];
    fields[0] = 0x0102_0304;
    fields[1] = 1;
    fields[2] = 0;
    let columns = crate::characters::char_section_columns(profile);
    fields[columns.section_type] = 3;
    fields[columns.variation] = 71;
    fields[columns.color] = 9;
    fields[columns.flags] = flags;
    let mut bytes = Vec::new();
    bytes.extend_from_slice(b"WDBC");
    bytes.extend_from_slice(&1u32.to_le_bytes());
    bytes.extend_from_slice(&10u32.to_le_bytes());
    bytes.extend_from_slice(&40u32.to_le_bytes());
    bytes.extend_from_slice(&1u32.to_le_bytes());
    for field in fields {
        bytes.extend_from_slice(&field.to_le_bytes());
    }
    bytes.push(0);
    parse(
        &bytes,
        crate::characters::char_sections_schema(profile),
        "synthetic CharSections",
    )
    .expect("parse synthetic CharSections")
}

#[test]
fn wrath_char_sections_require_the_player_flag() {
    let wrath = DataProfile::Wrath {
        locale: "enUS".to_string(),
    };
    let sentinel = (1, 0, 3, 71, 9);

    assert!(
        !available_sections_from_records(&char_sections_fixture(&wrath, 0), &wrath)
            .contains(&sentinel)
    );
    assert!(
        available_sections_from_records(&char_sections_fixture(&wrath, 1), &wrath)
            .contains(&sentinel)
    );
}

/// Build 12340's `ChrRaces`: clientFileString is column 11 (`Scourge`, `BloodElf`), the name
/// 14, and the customization tokens 65/66/67, as `GetHairCustomization` (`+0x4c`) and
/// `GetFacialHairCustomization` (`+0x44` by sex) read them.
#[test]
fn chr_races_reads_the_12340_file_strings_names_and_tokens() {
    let data = crate::wow_data_or_skip!();
    let mut chain = crate::open_chain(&data).expect("chain");
    let c = CharCreateCatalog::load(&mut chain).expect("catalog");
    assert_eq!(c.race_file(5), Some("Scourge"));
    assert_eq!(c.race_file(10), Some("BloodElf"));
    assert_eq!(c.race_name(4, 0), Some("Night Elf"));
    assert_eq!(c.race_name(5, 1), Some("Undead"));
    assert_eq!(c.hair_customization(6), Some("HORNS"));
    assert_eq!(c.facial_hair_customization(8, 0), Some("TUSKS"));
    assert_eq!(c.facial_hair_customization(1, 1), Some("PIERCINGS"));
    assert_eq!(c.facial_hair_customization(1, 0), Some("NORMAL"));
}

#[test]
fn start_outfit_copies_a_missing_pair_from_the_first_race_with_one() {
    let item = |display_id| StartOutfitItem {
        display_id,
        inv_type: 5,
    };
    let c = CharCreateCatalog {
        displays: HashMap::new(),
        files: HashMap::new(),
        custom_tokens: HashMap::new(),
        names: HashMap::new(),
        combos: HashSet::new(),
        ranges: HashMap::new(),
        start_outfits: HashMap::from([
            ((1, 2, 0), vec![item(10)]),
            ((10, 2, 0), vec![item(20)]),
            ((3, 6, 1), vec![item(30)]),
        ]),
    };
    assert_eq!(c.start_outfit(10, 2, 0), [item(20)], "an own row wins");
    assert_eq!(
        c.start_outfit(2, 2, 0),
        [item(10)],
        "Orc paladin copies Human's"
    );
    assert_eq!(
        c.start_outfit(8, 6, 1),
        [item(30)],
        "first race in order with the kit"
    );
    assert!(c.start_outfit(8, 6, 0).is_empty(), "no race has it");
}

/// Packs-only installs ship races 1, 4 and 10 only: the self-check covers those, not all ten.
#[test]
fn self_check_covers_only_the_races_present() {
    let profile = DataProfile::default();
    let tok = (
        ["NORMAL".to_string(), "NORMAL".to_string()],
        "NORMAL".to_string(),
    );
    let dial = DialRanges {
        skin: 1,
        face: 1,
        hair_style: 1,
        hair_color: 1,
        facial_hair: 1,
    };
    let races = [1u8, 4, 10];
    let mut c = CharCreateCatalog {
        displays: races.iter().map(|&r| (r, (100, 101))).collect(),
        files: HashMap::new(),
        custom_tokens: races.iter().map(|&r| (r, tok.clone())).collect(),
        names: HashMap::new(),
        combos: HashSet::new(),
        ranges: races
            .iter()
            .flat_map(|&r| [((r, 0), dial), ((r, 1), dial)])
            .collect(),
        start_outfits: HashMap::new(),
    };
    c.self_check(&profile).expect("races 1, 4, 10 pass");
    c.displays.insert(4, (0, 101));
    assert!(
        c.self_check(&profile).is_err(),
        "a shipped race stays strict"
    );
}

#[test]
fn a_padded_hair_table_counts_only_its_own_styles() {
    let ours = [(2, 0), (3, 0), (4, 0), (0, 1)];
    let haired = [(2, 0), (3, 0), (4, 0)];
    let padded: Vec<_> = ours.iter().chain(haired.iter().cycle().take(13)).copied().collect();
    assert_eq!(style_count(&padded), 4);
    assert_eq!(style_count(&ours), 4);
    // stock: no repeat, every row counts; a lone bald row is one style
    assert_eq!(style_count(&[(1, 1), (2, 0), (2, 1)]), 3);
    assert_eq!(style_count(&[(0, 1)]), 1);
}
