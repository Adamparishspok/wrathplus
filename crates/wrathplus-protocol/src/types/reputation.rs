//! The reputation pane's send verbs (vmangos `Misc.cpp`). A faction is addressed by its
//! reputation-list id (`Faction.dbc` `reputationIndex`, its `SMSG_INITIALIZE_FACTIONS` slot),
//! never by the DBC id or the panel row. None is acked: at-war and inactive return only at the
//! next login, so the client keeps its own copy; the watched index returns as a descriptor update.

/// Length of the reputation list `SMSG_INITIALIZE_FACTIONS` is positional in; every `repListId` on
/// this wire indexes it. 3.3.5a sends 128 slots (AzerothCore `ReputationMgr::SendInitialReputations`
/// writes count `0x80`; `wrath_session.rs` decodes it); vmangos 1.12 used 64 (`Misc.h:607`). Stock
/// WotLK `Faction.dbc` already uses `reputationIndex` up to 104, so 64 dropped live updates past 63.
pub const FACTION_LIST_LEN: usize = 128;

/// "Watch no faction" for `CMSG_SET_WATCHED_FACTION` and `PLAYER_FIELD_WATCHED_FACTION_INDEX`. Not
/// 0: slot 0 is a real faction (Bloodsail Buccaneers) and vmangos stores the value as sent
/// (`HandleSetWatchedFactionOpcode`). FrameXML's row 0 means none; the binding maps it to this.
pub const WATCHED_FACTION_NONE: i32 = -1;
