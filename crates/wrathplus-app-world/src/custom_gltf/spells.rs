//! Per-spell cast animations for the glTF hero, the WoW way: a spell's `SpellVisual` kit names an `AnimationData` id and the
//! model plays the clip for that id. The lab pack `lab-anims` (`tools/spell_anims.py`) appends one id per class and spell
//! type (506 and up, Fallback to the stock directed/omni/special id) and points the class's spells at them; this maps those
//! ids to the hero's baked clips, the way `clip_for` maps 18 and 27 to Attack2H and Ready2H. A body without the clip falls
//! back to its generic `Cast`.
//!
//! Also the draw/stow ceremony of the hero glTF: the driver's sheath ceremony (`creature_anim/sheath.rs`) runs as in WoW and
//! reports its leg (Sheath 89 or HipSheath 90, drawing or stowing); the follower plays the matching Mixamo clip on the
//! upper body and moves the weapon between its sheath point and the hand at the frame where the hand is on the hilt.

use super::Pick;

/// Spell-type animation ids (`tools/spell_anims.py rust`): id, clips tried in order.
const SPELL_CLIPS: &[(u16, Pick)] = &[
    (
        506,
        &[("Warrior_Strike", false), ("Cast", false), ("Idle", true)],
    ), // LabSpellWarriorStrike
    (
        507,
        &[("Warrior_Rend", false), ("Cast", false), ("Idle", true)],
    ), // LabSpellWarriorRend
    (
        508,
        &[("Warrior_Shout", false), ("Cast", false), ("Idle", true)],
    ), // LabSpellWarriorShout
    (
        509,
        &[("Warrior_Rage", false), ("Cast", false), ("Idle", true)],
    ), // LabSpellWarriorRage
    (
        510,
        &[("Warrior_Clap", false), ("Cast", false), ("Idle", true)],
    ), // LabSpellWarriorClap
    (
        511,
        &[("Warrior_Bash", false), ("Cast", false), ("Idle", true)],
    ), // LabSpellWarriorBash
    (
        512,
        &[("Paladin_Judge", false), ("Cast", false), ("Idle", true)],
    ), // LabSpellPaladinJudge
    (
        513,
        &[("Paladin_Seal", false), ("Cast", false), ("Idle", true)],
    ), // LabSpellPaladinSeal
    (
        514,
        &[("Paladin_Heal", false), ("Cast", false), ("Idle", true)],
    ), // LabSpellPaladinHeal
    (
        515,
        &[("Paladin_Bless", false), ("Cast", false), ("Idle", true)],
    ), // LabSpellPaladinBless
    (
        516,
        &[("Paladin_Hammer", false), ("Cast", false), ("Idle", true)],
    ), // LabSpellPaladinHammer
    (
        517,
        &[("Hunter_Shot", false), ("Cast", false), ("Idle", true)],
    ), // LabSpellHunterShot
    (
        518,
        &[("Hunter_Mark", false), ("Cast", false), ("Idle", true)],
    ), // LabSpellHunterMark
    (
        519,
        &[("Hunter_Strike", false), ("Cast", false), ("Idle", true)],
    ), // LabSpellHunterStrike
    (
        520,
        &[("Hunter_Call", false), ("Cast", false), ("Idle", true)],
    ), // LabSpellHunterCall
    (
        521,
        &[("Rogue_Stab", false), ("Cast", false), ("Idle", true)],
    ), // LabSpellRogueStab
    (
        522,
        &[("Rogue_Backstab", false), ("Cast", false), ("Idle", true)],
    ), // LabSpellRogueBackstab
    (
        523,
        &[("Rogue_Stealth", false), ("Cast", false), ("Idle", true)],
    ), // LabSpellRogueStealth
    (
        524,
        &[("Rogue_Gouge", false), ("Cast", false), ("Idle", true)],
    ), // LabSpellRogueGouge
    (
        525,
        &[("Priest_Smite", false), ("Cast", false), ("Idle", true)],
    ), // LabSpellPriestSmite
    (
        526,
        &[("Priest_Heal", false), ("Cast", false), ("Idle", true)],
    ), // LabSpellPriestHeal
    (
        527,
        &[("Priest_Shield", false), ("Cast", false), ("Idle", true)],
    ), // LabSpellPriestShield
    (
        528,
        &[("Priest_Pain", false), ("Cast", false), ("Idle", true)],
    ), // LabSpellPriestPain
    (
        529,
        &[("Shaman_Bolt", false), ("Cast", false), ("Idle", true)],
    ), // LabSpellShamanBolt
    (
        530,
        &[("Shaman_Shock", false), ("Cast", false), ("Idle", true)],
    ), // LabSpellShamanShock
    (
        531,
        &[("Shaman_Heal", false), ("Cast", false), ("Idle", true)],
    ), // LabSpellShamanHeal
    (
        532,
        &[("Shaman_Totem", false), ("Cast", false), ("Idle", true)],
    ), // LabSpellShamanTotem
    (
        533,
        &[("Shaman_Weapon", false), ("Cast", false), ("Idle", true)],
    ), // LabSpellShamanWeapon
    (
        534,
        &[("Mage_Bolt", false), ("Cast", false), ("Idle", true)],
    ), // LabSpellMageBolt
    (
        535,
        &[("Mage_Bolt_Pre", true), ("Cast", false), ("Idle", true)],
    ), // LabReadyMageBolt
    (
        536,
        &[("Mage_Nova", false), ("Cast", false), ("Idle", true)],
    ), // LabSpellMageNova
    (
        537,
        &[("Mage_Channel", true), ("Cast", false), ("Idle", true)],
    ), // LabSpellMageChannel
    (
        538,
        &[("Mage_Buff", false), ("Cast", false), ("Idle", true)],
    ), // LabSpellMageBuff
    (
        539,
        &[("Mage_Conjure", false), ("Cast", false), ("Idle", true)],
    ), // LabSpellMageConjure
    (
        540,
        &[("Warlock_Bolt", false), ("Cast", false), ("Idle", true)],
    ), // LabSpellWarlockBolt
    (
        541,
        &[("Warlock_Curse", false), ("Cast", false), ("Idle", true)],
    ), // LabSpellWarlockCurse
    (
        542,
        &[("Warlock_Fire", false), ("Cast", false), ("Idle", true)],
    ), // LabSpellWarlockFire
    (
        543,
        &[("Warlock_Drain", true), ("Cast", false), ("Idle", true)],
    ), // LabSpellWarlockDrain
    (
        544,
        &[("Warlock_Summon", false), ("Cast", false), ("Idle", true)],
    ), // LabSpellWarlockSummon
    (
        545,
        &[("Druid_Bolt", false), ("Cast", false), ("Idle", true)],
    ), // LabSpellDruidBolt
    (
        546,
        &[("Druid_Heal", false), ("Cast", false), ("Idle", true)],
    ), // LabSpellDruidHeal
    (
        547,
        &[("Druid_Buff", false), ("Cast", false), ("Idle", true)],
    ), // LabSpellDruidBuff
    (
        548,
        &[("Druid_Roots", false), ("Cast", false), ("Idle", true)],
    ), // LabSpellDruidRoots
    (
        549,
        &[("Druid_Form", false), ("Cast", false), ("Idle", true)],
    ), // LabSpellDruidForm
];

/// The clips for a lab spell-type animation id, `None` for any other id.
pub(crate) fn spell_pick(id: u16) -> Option<Pick> {
    SPELL_CLIPS.iter().find(|c| c.0 == id).map(|c| c.1)
}

/// The ceremony clips and the seconds into each where the weapon changes hands: the frame at which the hand is on the
/// hilt (draw) or the blade is home (stow), read off `docs/spell-anims-ceremony.png` at 30 fps.
const CEREMONY: [(&str, f32); 4] = [
    ("Draw1H", 0.20),
    ("Draw2H", 0.27),
    ("Sheathe1H", 0.55),
    ("Sheathe2H", 0.40),
];

/// The clip and swap time for a ceremony leg: `sheath_id` is the driver's Sheath 89 (back, two-hander) or HipSheath 90.
pub(crate) fn ceremony_clip(sheath_id: u16, drawing: bool) -> (&'static str, f32) {
    let i = match (sheath_id == 90, drawing) {
        (true, true) => 0,
        (false, true) => 1,
        (true, false) => 2,
        (false, false) => 3,
    };
    CEREMONY[i]
}

/// The left arm's shield clips (the right arm's Draw2H/Sheathe2H mirrored onto the left arm only by `tools/mirror_arm.py`):
/// the hand on the shield at the grip frame (draw), the shield on the back (stow), in seconds.
const SHIELD_CEREMONY: [(&str, f32); 2] = [("DrawShield", 0.27), ("SheatheShield", 0.40)];

/// Whether a ceremony leg is the left hand's shield: the offhand slot's Sheath 89 (a back-stowed shield; a bow is slot 2).
pub(crate) fn is_shield_leg(arm: usize, sheath_id: u16, slot: u8) -> bool {
    arm == 1 && slot == 1 && sheath_id == 89
}

/// A draw or stow in flight on a follower.
pub(crate) struct Ceremony {
    pub(crate) clip: &'static str,
    pub(crate) drawing: bool,
    /// A left-arm clip: it keys only the left arm, so the right arm's own clip can play with it.
    pub(crate) shield: bool,
    swap_at: f32,
    t: f32,
}

impl Ceremony {
    pub(crate) fn new(sheath_id: u16, drawing: bool, shield: bool) -> Self {
        let (clip, swap_at) = if shield {
            SHIELD_CEREMONY[usize::from(!drawing)]
        } else {
            ceremony_clip(sheath_id, drawing)
        };
        Self {
            clip,
            drawing,
            shield,
            swap_at,
            t: 0.0,
        }
    }

    pub(crate) fn advance(&mut self, dt: f32) {
        self.t += dt;
    }

    /// Whether the weapon is on its sheath point now: `stowed` is the committed state's side (the driver commits it when
    /// the ceremony starts), so until the swap time the weapon is still where the ceremony left it.
    pub(crate) fn stowed_now(&self, stowed: bool) -> bool {
        stowed == (self.t >= self.swap_at)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_lab_id_maps_to_its_own_clip_with_cast_fallback() {
        let ids: Vec<u16> = SPELL_CLIPS.iter().map(|c| c.0).collect();
        assert_eq!(ids, (506..506 + ids.len() as u16).collect::<Vec<_>>());
        let names: std::collections::HashSet<_> = SPELL_CLIPS.iter().map(|c| c.1[0].0).collect();
        assert_eq!(names.len(), ids.len(), "one clip per id");
        assert_eq!(spell_pick(506).unwrap()[0], ("Warrior_Strike", false));
        assert_eq!(spell_pick(506).unwrap().last(), Some(&("Idle", true)));
        assert!(spell_pick(505).is_none() && spell_pick(53).is_none() && spell_pick(600).is_none());
    }

    #[test]
    fn clip_for_routes_lab_ids_and_leaves_stock_ones() {
        assert_eq!(
            super::super::clip_for(Some(506), false, false)[0],
            ("Warrior_Strike", false)
        );
        assert_eq!(
            super::super::clip_for(Some(53), false, false)[0],
            ("Cast", false)
        );
        assert_eq!(
            super::super::clip_for(Some(590), false, false)[0],
            ("Cast", false),
            "an unassigned lab id falls back to Cast"
        );
        assert_eq!(super::super::clip_for(Some(506), true, false)[0].0, "Death");
    }

    #[test]
    fn unarmed_ready_punches_and_shield_block_have_their_own_clips() {
        use super::super::clip_for;
        assert_eq!(clip_for(Some(25), false, false)[0], ("ReadyUnarmed", true));
        assert_eq!(
            clip_for(Some(26), false, false)[0],
            ("Ready", true),
            "a 1H ready keeps its own"
        );
        assert_eq!(
            clip_for(Some(16), false, false)[0],
            ("AttackUnarmed", false)
        );
        assert_eq!(
            clip_for(Some(16), false, true)[0],
            ("AttackUnarmedB", false)
        );
        assert_eq!(
            clip_for(Some(17), false, false)[0],
            ("Attack1", false),
            "a sword swing is not a punch"
        );
        assert!(
            clip_for(Some(16), false, false).contains(&("Attack1", false)),
            "a file without punches swings"
        );
        assert_eq!(clip_for(Some(24), false, false)[0], ("ShieldBlock", false));
        assert_eq!(
            clip_for(Some(24), false, false).last(),
            Some(&("Idle", true))
        );
    }

    #[test]
    fn the_left_arm_plays_its_own_shield_ceremony() {
        assert!(is_shield_leg(1, 89, 1));
        assert!(
            !is_shield_leg(0, 89, 0),
            "the right arm's back draw is Draw2H"
        );
        assert!(
            !is_shield_leg(1, 89, 2),
            "a bow in the left hand is not a shield"
        );
        assert!(
            !is_shield_leg(1, 90, 1),
            "a hip-sheathed offhand is not a shield"
        );
        let d = Ceremony::new(89, true, true);
        assert_eq!((d.clip, d.drawing, d.shield), ("DrawShield", true, true));
        assert_eq!(Ceremony::new(89, false, true).clip, "SheatheShield");
        assert_eq!(Ceremony::new(89, true, false).clip, "Draw2H");
        // The shield leaves the back at the grip frame, and goes back on it at the stow's.
        let mut c = Ceremony::new(89, true, true);
        assert!(
            c.stowed_now(false),
            "committed drawn, hand not there yet: still on the back"
        );
        c.advance(0.3);
        assert!(!c.stowed_now(false), "past the grip frame: in the hand");
    }

    #[test]
    fn ceremony_clip_by_sheath_id_and_direction() {
        assert_eq!(ceremony_clip(89, true).0, "Draw2H");
        assert_eq!(ceremony_clip(89, false).0, "Sheathe2H");
        assert_eq!(ceremony_clip(90, true).0, "Draw1H");
        assert_eq!(ceremony_clip(90, false).0, "Sheathe1H");
    }

    #[test]
    fn the_weapon_changes_hands_at_the_swap_time() {
        // Draw: on the back until the hand is on the hilt, then in the hand.
        let mut c = Ceremony::new(89, true, false);
        assert!(
            c.stowed_now(false),
            "committed state says drawn, the weapon is still on the back"
        );
        c.advance(0.2);
        assert!(c.stowed_now(false));
        c.advance(0.1);
        assert!(
            !c.stowed_now(false),
            "past 0.27 s the weapon is in the hand"
        );
        // Stow: in the hand until the blade is home, then on the back.
        let mut c = Ceremony::new(89, false, false);
        assert!(
            !c.stowed_now(true),
            "committed state says stowed, the weapon is still in the hand"
        );
        c.advance(0.5);
        assert!(c.stowed_now(true));
    }
}
