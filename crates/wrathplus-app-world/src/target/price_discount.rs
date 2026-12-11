//! The price discount the client takes off the two prices it computes from its own DBCs: the repair cost (`0x4faf30`, caller `0x4faf8a`) and the
//! taxi map's fare (`0x4dc3d0`, callers `0x4dc45d` and `0x4dc4a2`). The merchant's goods and the
//! trainer's services are the server's prices, shown as sent.

use crate::app_core::session::ObjectStore;
#[cfg(any(test, feature = "test-support"))]
use crate::net::Reputations;

#[cfg(any(test, feature = "test-support"))]
use super::Factions;

/// Wrath: 3.3.5 has no honor ranks (`PLAYER_BYTES_3` byte 2 is the PvP title), so only the
/// reputation term applies, 5% per rank above Neutral, as AzerothCore charges it
/// (`Player::GetReputationPriceDiscount`, used for repairs and taxi fares). The 12340 client's own
/// routine is untraced; the vendor's reaction toward the player stands in for the rank, which
/// reaches 7 at Exalted (`005d0600` is uncapped).
fn wrath_price_discount(reaction: u8) -> f64 {
    const NEUTRAL: u8 = 3;
    0.05 * f64::from(reaction.saturating_sub(NEUTRAL))
}

/// [`wrath_price_discount`] for `vendor` and the player, by the player's reputation rank with the
/// vendor's faction ([`super::RelationInputs::price_rank`]): what the server charges, so the cost
/// shown is the cost taken. (The vendor's reaction stood in for the rank before; it is Friendly for
/// every vendor of the player's own banner, 5% off on screen and nothing at the till.)
pub fn vendor_price_discount(
    relations: &super::RelationInputs,
    vendor: &ObjectStore,
    player: &ObjectStore,
) -> f64 {
    wrath_price_discount(relations.price_rank(vendor, player))
}

/// A fixture off the install's `Faction.dbc`: the catalog, a `FactionTemplate` of Stormwind
/// (faction 72, which has a reputation slot) and a reputation table putting a human warrior
/// (`UNIT_FIELD_BYTES_0` = [`HUMAN_WARRIOR`]) at `total` standing with it.
#[cfg(any(test, feature = "test-support"))]
pub fn stormwind_fixture(
    chain: &mut wrathplus_formats::Chain,
    total: i32,
) -> (Factions, u32, Reputations) {
    const STORMWIND: u32 = 72;
    let catalog = wrathplus_formats::load_faction_catalog(chain).expect("Faction.dbc");
    let template = (1u32..4096)
        .find(|&id| catalog.template(id).is_some_and(|t| t.faction == STORMWIND))
        .expect("a Stormwind template");
    let info = catalog
        .reputation_faction(STORMWIND)
        .expect("Stormwind has a reputation slot");
    let slot = usize::try_from(info.rep_index).expect("a slot index");
    let mut reps = vec![(0u8, 0i32); slot + 1];
    reps[slot].1 = total - info.base_for(1, 1);
    (Factions::from_catalog(catalog), template, Reputations(reps))
}

/// `UNIT_FIELD_BYTES_0` of a human (race 1) warrior (class 1), for [`stormwind_fixture`].
#[cfg(any(test, feature = "test-support"))]
pub const HUMAN_WARRIOR: u32 = 1 | (1 << 8);

/// A human warrior player as the native reaction reads one: player-typed, player-controlled,
/// faction template 1 and [`HUMAN_WARRIOR`], with `extra` (descriptor index, value) pairs over it.
#[cfg(any(test, feature = "test-support"))]
pub fn human_warrior_player(extra: &[(u16, u32)]) -> wrathplus_protocol::ObjectFields {
    use wrathplus_protocol::types::Field;
    let mut fields = wrathplus_protocol::ObjectFields::from_fields(&[
        (Field::ObjectType, 0x19),
        (Field::UnitFlags, 8),
        (Field::UnitFactionTemplate, 1),
        (Field::UnitBytes0, HUMAN_WARRIOR),
    ]);
    fields.merge(wrathplus_protocol::ObjectFields::from_pairs(extra));
    fields
}

#[cfg(test)]
mod tests {
    use super::*;
    use wrathplus_protocol::types::Field;
    use wrathplus_protocol::ObjectFields;

    const FIELD_UNIT_FACTIONTEMPLATE: u16 = Field::UnitFactionTemplate.index();

    /// Wrath: 5% per rank above Neutral, never the 1.12 honor steps.
    #[test]
    fn the_wrath_discount_is_the_reputation_ladder_only() {
        let d = super::wrath_price_discount;
        assert_eq!(d(3), 0.0);
        assert_eq!(d(1), 0.0);
        assert!((d(4) - 0.05).abs() < 1e-12);
        assert!((d(5) - 0.10).abs() < 1e-12);
        assert!((d(7) - 0.20).abs() < 1e-12);
    }

    /// The reputation term reads the vendor's reaction to the player, the standing rank: Friendly
    /// (8999) earns 5%, Honored (9000) 10%.
    #[test]
    fn the_reputation_term_is_the_vendors_reaction_to_the_player() {
        let data = wrathplus_formats::wow_data_or_skip!();
        let mut chain = wrathplus_formats::open_chain(&data).expect("open chain");
        for (total, want) in [(8999, 0.05), (9000, 0.10)] {
            let (factions, template, reps) = stormwind_fixture(&mut chain, total);
            let vendor = ObjectStore(ObjectFields::from_pairs(&[(
                FIELD_UNIT_FACTIONTEMPLATE,
                template,
            )]));
            let me = ObjectStore(human_warrior_player(&[]));
            let reaction =
                super::super::ring_reaction(Some(&factions), &reps, Some(&vendor), Some(&me));
            let got = wrath_price_discount(reaction);
            assert!((got - want).abs() < 1e-12, "standing {total}: got {got:e}");
        }
    }
}
