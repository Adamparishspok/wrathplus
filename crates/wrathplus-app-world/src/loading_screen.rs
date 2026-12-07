//! The loading screen: the full-screen splash and progress bar over world entry and cross-map
//! teleports. The art resolves `Map.dbc` → `LoadingScreens.dbc` → BLP for every map kind; the bar
//! is two layers, `Loading-BarBorder` and `Loading-BarFill` (Background, Glow and Glass are never
//! drawn in 1.12).
//!
//! Event-raised and readiness-cleared, as in the reference: it rises at the character pick's
//! `Connected` edge and at `SMSG_TRANSFER_PENDING` (the reference's two entries into `0x406640`'s
//! tail) and clears on a per-frame readiness poll. The reference's one blocking stretch
//! (`SMSG_NEW_WORLD`'s `0x401b00` defers `0x401bc0` onto the deadline heap, drained at `0x420d0c`)
//! also suppresses input, which this client builds explicitly ([`input`]).
//!
//! A destination snap only ends a raise's wait ([`LoadingScreen::snap_landed`]). The screen clears
//! when the destination is scene-presentable ([`WorldLoadProgress`]), never on the body reaching
//! the ground.

use bevy::prelude::*;
use std::collections::HashMap;

use wrathplus_formats::{load_loading_screens, LoadingScreenCatalog};

use wrathplus_assets::LockRecover;
use wrathplus_assets::MapCatalogRes;
use wrathplus_assets::{AssetSet, WorldAssets};
use wrathplus_world::schedule::WorldStage;
use wrathplus_world::terrain_stream::WorldLoadProgress;
use wrathplus_world::world_map::CurrentMap;

/// The cover's input half: while it is up the client takes no input (a source cut in `PreUpdate`).
mod input;
pub use input::CoverInput;
/// The startup cover: up until the warm pass has compiled the pipelines, before the login draws.
mod startup;

// The bar, from the `LoadingScreen.cpp` descriptor table at `0x7ffd34` (read by `0x407150`):
// entry {cx, cy, halfW, halfH}, rect [cx ± halfW·0.5] × [cy ± halfH·0.5], fill right edge
// left + progress·halfW; Border {0.5, 0.075, 0.600, 0.050}, Fill {0.5, 0.075, 0.525, 0.025}.
// Viewport fractions, `cy` measured up from the bottom edge (Bevy UI `bottom:`).
const BORDER_LEFT: f32 = 0.200; // 0.5 − 0.600·0.5
const BORDER_WIDTH: f32 = 0.600;
const BORDER_BOTTOM: f32 = 0.050; // 0.075 − 0.050·0.5
const BORDER_HEIGHT: f32 = 0.050;
const FILL_LEFT: f32 = 0.2375; // 0.5 − 0.525·0.5
const FILL_BOTTOM: f32 = 0.0625; // 0.075 − 0.025·0.5
const FILL_HEIGHT: f32 = 0.025;
const FILL_MAX_WIDTH: f32 = 0.525; // halfW; fill width = progress · FILL_MAX_WIDTH

/// The glue and loading screens are authored 4:3; on a wider window the reference fits them to
/// height and pillarboxes. The square BLP is stretched to this aspect.
const BACKDROP_ASPECT: f32 = 4.0 / 3.0;
/// Consecutive fully resident frames before the clear: debounces the post-teleport frame where
/// `ready` reads 0 against a nonzero `total`.
const CLEAR_AFTER_READY_FRAMES: u32 = 3;
/// Once the screen has been up this long, log which term still blocks the clear, every
/// [`WAIT_LOG_EVERY`] seconds.
const WAIT_LOG_AFTER: f32 = 3.0;
const WAIT_LOG_EVERY: f32 = 2.0;
/// Seconds into a wait before the destination map's terrain is checked; a map whose WDT no pack or
/// archive has never becomes resident, so the screen gives up with an error instead of hanging.
const MISSING_MAP_CHECK_AFTER: f32 = 5.0;
/// Seconds the world may want nothing at all (a port to a spot with no terrain tile: an instance, bad
/// coordinates) before the cover gives up; a little over the mover's own 2 s, so the body is released first.
const EMPTY_WORLD_GRACE: f32 = 3.0;
/// Hard ceiling (s) on one cover, whatever the streamer reports: 5 s over the mover's settle cap, so the
/// body is released first. Same override as the mover's, `$WRATHPLUS_SETTLE_HARD_SECS` (default 30).
const LOADING_HARD_MARGIN: f32 = 5.0;

fn loading_hard_secs() -> f32 {
    static V: std::sync::OnceLock<f32> = std::sync::OnceLock::new();
    *V.get_or_init(|| {
        std::env::var("WRATHPLUS_SETTLE_HARD_SECS")
            .ok()
            .and_then(|v| v.parse::<f32>().ok())
            .filter(|v| *v > 0.0)
            .unwrap_or(30.0)
            + LOADING_HARD_MARGIN
    })
}
/// How far (yd) a same-map snap must move the body to count as a load. It clears every combat
/// relocation (charge and intercept 25 yd, blink 20, knockbacks under 30), which also ends in a
/// server teleport and must never black out the screen.
const SNAP_LOAD_MIN_YD: f32 = 100.0;

/// Consecutive covered, in-world frames before the cover is on the glass: renders are serial, so
/// at 3 the two frames before have presented.
const COVER_PRESENT_FRAMES: u32 = 3;

/// Whether the entry cover has reached the glass. The first covered frame is the first whose
/// render can draw the cover, so synchronous work on it freezes character select on screen.
/// Counted in `First` so `PreUpdate` and `Update` readers see the same frame's answer.
#[derive(Resource, Default)]
pub struct EntryCover {
    /// Consecutive covered+in-world frames; reset the moment either goes false.
    frames: u32,
}

impl EntryCover {
    /// Whether the cover has had enough frames to reach the glass; true when no cover is up, since
    /// a consumer would otherwise wait forever (a capture that boots straight in world).
    pub fn presented(&self) -> bool {
        self.frames == 0 || self.frames >= COVER_PRESENT_FRAMES
    }

    /// A cover is up and not yet presented: a renderer draws nothing but the cover this frame.
    pub(crate) fn owes_a_present(&self) -> bool {
        self.frames > 0 && self.frames < COVER_PRESENT_FRAMES
    }

    /// A cover is up and the client is in world, or the startup cover is up.
    pub(crate) fn covering(&self) -> bool {
        self.frames > 0
    }

    /// Covered frames so far.
    #[cfg(test)]
    pub(crate) fn frames(&self) -> u32 {
        self.frames
    }
}

impl EntryCover {
    /// One frame's count; the system and the tests both go through this.
    pub fn tick(&mut self, covered: bool) {
        self.frames = if covered {
            self.frames.saturating_add(1)
        } else {
            0
        };
    }
}

/// `First`: advance or reset the covered-frame count.
fn count_entry_cover(
    screen: Res<LoadingScreen>,
    state: Res<State<crate::app_core::state::ClientState>>,
    mut cover: ResMut<EntryCover>,
) {
    let in_world = *state.get() == crate::app_core::state::ClientState::InWorld;
    cover.tick(screen.covering() && (in_world || screen.startup));
}

/// The `LoadingScreenID` → BLP path table; [`MapCatalogRes`] maps a map to its `LoadingScreenID`.
#[derive(Resource)]
struct LoadingScreenCatalogRes(LoadingScreenCatalog);

/// What a raise means for the tip of the day.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum TipEdge {
    /// The glue→world entry: pick the next row and advance the cursor.
    Pick,
    /// Every other raise: this screen carries no tip.
    Clear,
}

/// Loading-screen state machine (event-raised, readiness-cleared).
#[derive(Resource, Default)]
pub struct LoadingScreen {
    active: bool,
    /// A raise from an entry edge holds until the destination snap lands, so the old location's
    /// residency cannot clear a screen raised for the new one (at world entry the login vista is
    /// resident well before `SMSG_LOGIN_VERIFY_WORLD`).
    awaiting_snap: bool,
    /// The map this screen's art resolves from, the reference's `[0x82f00c]`, set by every raise;
    /// `None` is its `-1`, no backdrop. Not `CurrentMap`: vmangos can relocate a character inside
    /// `Player::LoadFromDB` (`Player.cpp:15020`), under a live screen. Its writers: `0x4067e6` and
    /// `0x4072d3` store a map id, `0x406d0e`, `0x4073d4` and `0x407e59` store `-1`.
    map: Option<u32>,
    /// The reference's `[0x882e04]` texture handle, which latches the art: `0x406cf0` reads the map
    /// id only to reject `-1`, and `0x406cfc`/`0x406d01`/`0x406d03` skip the resolver `0x406e20`
    /// while it is set. Cleared by [`Self::dismiss`], never by a raise.
    art_resolved: bool,
    /// Plain black cover with no art or bar, for the world→glue cut; dropped once the state leaves
    /// `InWorld`.
    blackout: bool,
    /// Consecutive presentable frames while active ([`CLEAR_AFTER_READY_FRAMES`]).
    ready_frames: u32,
    /// Bar fill, 0..1, monotonic within a load: the raw residency ratio dips as the view moves.
    displayed: f32,
    /// Decoded backdrop art by BLP path.
    art_cache: HashMap<String, Handle<Image>>,
    /// Which tip the next raise carries, taken by [`crate::game_tip::drive_game_tip`].
    pub(crate) tip_edge: Option<TipEdge>,
    /// Capture only: the clear is skipped while set ([`Self::hold_for_capture`]).
    held: bool,
    /// The startup cover ([`startup`]): black, lifted by the warm pass, never by residency.
    startup: bool,

    /// `Time::elapsed_secs` at the last raise and at the last wait log line.
    active_since: f32,
    last_wait_log: f32,
    /// This raise's missing-map check ran ([`MISSING_MAP_CHECK_AFTER`]).
    map_checked: bool,
    /// First frame of this raise on which the world wanted nothing at all (0 tiles, no backlog);
    /// the cover gives up on it after [`EMPTY_WORLD_GRACE`].
    empty_since: Option<f32>,
    /// The avatar's position last frame, to measure a snap (applied in `Input`, a stage earlier).
    last_pos: Option<Vec3>,
}

impl LoadingScreen {
    /// Whether the opaque cover is up; the world camera renders under it, never behind the glue.
    pub fn covering(&self) -> bool {
        self.active
    }

    /// Whether the startup cover is up: the glue screens wait for it to lift.
    pub fn startup_covering(&self) -> bool {
        self.active && self.startup
    }
}

/// Run condition: no startup cover is up. The glue's theme waits on it, since the warm pass under
/// the cover stalls the main thread and would starve the stream.
pub(crate) fn no_startup_cover(screen: Option<Res<LoadingScreen>>) -> bool {
    !screen.is_some_and(|s| s.startup_covering())
}

impl LoadingScreen {
    /// An active cover, for tests.
    #[cfg(any(test, feature = "test-support"))]
    pub fn test_covering() -> Self {
        Self {
            active: true,
            ..Self::default()
        }
    }

    /// Take the pending raise's tip edge; read once, by [`crate::game_tip::drive_game_tip`].
    pub(crate) fn take_tip_edge(&mut self) -> Option<TipEdge> {
        self.tip_edge.take()
    }

    /// The capture instrument (`WOW_CAPTURE=loading-tip`): raise as the glue→world entry does,
    /// with art, bar and a `Pick` tip, and never clear. `map` latches the art as a raise's does.
    pub fn hold_for_capture(&mut self, map: Option<u32>) {
        self.active = true;
        self.blackout = false;
        self.awaiting_snap = false;
        self.map = map;
        self.held = true;
        self.tip_edge = Some(TipEdge::Pick);
    }

    /// Raise the screen for a fresh load, its art latched to `map` for its life (a caller with no
    /// announced destination passes the current map). Only an edge that reaches the reference's
    /// transition entries calls this, never a snap ([`Self::snap_landed`]).
    fn raise(&mut self, reason: &str, awaiting_snap: bool, map: Option<u32>, now: f32) {
        self.active = true;
        self.blackout = false;
        self.awaiting_snap = awaiting_snap;
        self.map = map;
        self.ready_frames = 0;
        self.displayed = 0.0; // restart the fill for the new load
        self.active_since = now;
        self.last_wait_log = now;
        self.map_checked = false;
        self.empty_since = None;
        // A load raised over the startup cover (a fast auto-login) is that load's now: lifting
        // the startup cover when the warm pass ends would reveal a world still streaming in.
        self.startup = false;
        info!("loading screen: up ({reason}, map {map:?})");
    }

    /// The destination snap (`SMSG_NEW_WORLD` or `SMSG_LOGIN_VERIFY_WORLD`) landed: it ends the
    /// raise's wait and nothing else, not the art, the tip or the bar. The reference's handlers
    /// (`0x401b00`, `0x401de0`) never touch the screen: the raise `0x406800` has three call sites,
    /// all inside `LoadingScreen.cpp`. `map` is `None` for a same-map teleport ack.
    fn snap_landed(&mut self, map: Option<u32>) {
        if let (Some(raised), Some(dest)) = (self.map, map) {
            if raised != dest {
                info!("loading screen: snap landed on map {dest} — raised for map {raised}, art holds");
            }
        }
        self.awaiting_snap = false;
    }

    /// A far snap: a screen already up is this snap's own, so the snap only ends its wait. Returns
    /// `true` when no screen is up and the caller should raise one, our backstop for a port with no
    /// announcing edge (the reference's blocking world load needs none).
    #[must_use]
    fn far_snap(&mut self, map: u32) -> bool {
        if !self.active {
            return true;
        }
        self.snap_landed(Some(map));
        false
    }

    /// The dismiss (the reference's `0x407e80`), the only place a tip clears: `[0x882e10]`'s
    /// writers are the `EnterWorld` setter `0x406630` and `0x407f2b` here.
    fn dismiss(&mut self) {
        self.active = false;
        self.blackout = false;
        self.tip_edge = Some(TipEdge::Clear);
        // `0x407ed7` clears `[0x882e04]`: the next screen resolves its own art.
        self.art_resolved = false;
        self.startup = false;
    }
}

// UI entity markers.
#[derive(Component)]
struct LoadingRoot;
#[derive(Component)]
struct LoadingBackdrop;
#[derive(Component)]
struct LoadingBarFill;
#[derive(Component)]
struct LoadingBarBorder;
/// The tip-of-the-day `Text` root; its coloured runs are children, rebuilt when the tip changes.
#[derive(Component)]
pub(crate) struct LoadingTip;

pub struct LoadingScreenPlugin;

impl Plugin for LoadingScreenPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<LoadingScreen>()
            .init_resource::<EntryCover>()
            // In `First`, ahead of every consumer in `PreUpdate` and `Update`.
            .add_systems(First, count_entry_cover)
            .add_systems(Startup, setup_loading_screen.after(AssetSet::Open))
            // In `WorldStage::Present`, after Input and Stream: a teleport snaps in Input and the
            // streamer refocuses in Stream, so the cover lands on the same frame, never a flash.
            .add_systems(Update, drive_loading_screen.in_set(WorldStage::Present));
        // The cover's input rule, registered here so the two cannot be registered apart.
        input::build(app);
        startup::build(app);
    }
}

/// Startup: load the LoadingScreens catalog and the bar textures, and spawn the hidden UI tree.
fn setup_loading_screen(
    mut commands: Commands,
    world_assets: Option<ResMut<WorldAssets>>,
    mut images: ResMut<Assets<Image>>,
) {
    // The black pillarbox root spawns unconditionally: `covering()` consumers act as covered while
    // the screen is active, so missing art must still leave a black cover.
    let root = commands
        .spawn((
            LoadingRoot,
            Node {
                position_type: PositionType::Absolute,
                width: Val::Percent(100.0),
                height: Val::Percent(100.0),
                justify_content: JustifyContent::Center,
                align_items: AlignItems::Center,
                ..default()
            },
            BackgroundColor(Color::BLACK),
            // UI already paints after the 3D scene; this orders within UI.
            GlobalZIndex(1000),
            Visibility::Hidden,
        ))
        .id();

    let Some(mut assets) = world_assets else {
        return;
    };

    // Catalog (LoadingScreenID → BLP path).
    match load_loading_screens(&mut assets.chain.lock_recover()) {
        Ok(c) => {
            info!("LoadingScreens.dbc: {} screens catalogued", c.len());
            commands.insert_resource(LoadingScreenCatalogRes(c));
        }
        Err(e) => {
            error!("LoadingScreens.dbc unavailable — plain black cover, no art: {e:#}");
            return;
        }
    }

    // The two layers 1.12 draws, as sRGB clamp sprites.
    let mut tex = |path: &str| assets.sprite_texture(path, &mut images);
    let Some(border) = tex("Interface\\Glues\\LoadingBar\\Loading-BarBorder.blp") else {
        error!("loading bar textures missing — plain black cover, no art");
        return;
    };
    let fill = tex("Interface\\Glues\\LoadingBar\\Loading-BarFill.blp").unwrap_or_default();

    commands.entity(root).with_children(|root| {
        // One 4:3 area fit to the viewport height and centred; the bar's fractions are relative
        // to it. Paint order is spawn order: backdrop, tip, fill, border.
        root.spawn(Node {
            width: Val::Vh(100.0 * BACKDROP_ASPECT),
            height: Val::Vh(100.0),
            position_type: PositionType::Relative,
            ..default()
        })
        .with_children(|area| {
            // Tinted black until the art resolves.
            area.spawn((
                LoadingBackdrop,
                ImageNode {
                    color: Color::BLACK,
                    image_mode: NodeImageMode::Stretch,
                    ..default()
                },
                Node {
                    position_type: PositionType::Absolute,
                    width: Val::Percent(100.0),
                    height: Val::Percent(100.0),
                    ..default()
                },
            ));
            // The tip, between the backdrop and the bar as in the reference (`0x406e12`,
            // `0x406e18`), placed in percent of this area, the space of `crate::game_tip`.
            area.spawn((LoadingTip, crate::game_tip::tip_bundle()));
            // The fill art is a horizontally uniform gradient, so scaling its width is a reveal.
            area.spawn((
                LoadingBarFill,
                Node {
                    position_type: PositionType::Absolute,
                    left: Val::Percent(FILL_LEFT * 100.0),
                    bottom: Val::Percent(FILL_BOTTOM * 100.0),
                    width: Val::Percent(0.0), // set each frame
                    height: Val::Percent(FILL_HEIGHT * 100.0),
                    ..default()
                },
                ImageNode {
                    image: fill,
                    image_mode: NodeImageMode::Stretch,
                    ..default()
                },
            ));
            // Border frame, on top.
            area.spawn((
                LoadingBarBorder,
                Node {
                    position_type: PositionType::Absolute,
                    left: Val::Percent(BORDER_LEFT * 100.0),
                    bottom: Val::Percent(BORDER_BOTTOM * 100.0),
                    width: Val::Percent(BORDER_WIDTH * 100.0),
                    height: Val::Percent(BORDER_HEIGHT * 100.0),
                    ..default()
                },
                ImageNode {
                    image: border,
                    image_mode: NodeImageMode::Stretch,
                    ..default()
                },
            ));
        });
    });
}

/// Per frame: observe the lifecycle edges, run the raise and clear rules, resolve the backdrop and
/// set the bar.
#[allow(clippy::type_complexity)]
/// Whether `map` can ever become resident: it has a Map.dbc directory and that directory's WDT is in
/// the data. `Err` names what is missing, for the give-up error.
fn map_terrain_present(
    map: u32,
    directory: Option<&str>,
    contains: impl Fn(&str) -> bool,
) -> Result<(), String> {
    let dir = directory.ok_or_else(|| format!("map {map} has no Map.dbc row"))?;
    let wdt = format!("World\\Maps\\{dir}\\{dir}.wdt");
    if contains(&wdt) {
        Ok(())
    } else {
        Err(format!(
            "map {map} ({dir}) is missing its terrain: no pack or archive has {wdt}"
        ))
    }
}

fn drive_loading_screen(
    mut screen: ResMut<LoadingScreen>,
    // Bundled to stay under Bevy's 16-parameter ceiling.
    stream: (
        Res<WorldLoadProgress>,
        Res<wrathplus_world::terrain_stream::ViewFocus>,
    ),
    current_map: Option<Res<CurrentMap>>,
    maps: Option<Res<MapCatalogRes>>,
    screens: Option<Res<LoadingScreenCatalogRes>>,
    mut assets: Option<ResMut<WorldAssets>>,
    mut images: ResMut<Assets<Image>>,
    mut root: Query<&mut Visibility, (With<LoadingRoot>, Without<LoadingBackdrop>)>,
    mut backdrop: Query<(&mut ImageNode, &mut Visibility), With<LoadingBackdrop>>,
    mut fill: Query<&mut Node, With<LoadingBarFill>>,
    mut bar_vis: Query<
        &mut Visibility,
        (
            Or<(With<LoadingBarFill>, With<LoadingBarBorder>)>,
            Without<LoadingRoot>,
            Without<LoadingBackdrop>,
        ),
    >,
    player: Option<Res<crate::app_core::player::Player>>,
    // Real time: `Time<Virtual>` clamps frames over 250 ms, and a load is made of those.
    time: Res<Time<Real>>,
    // The cover holds until the warm pass has compiled its pipelines.
    warm: Res<crate::pipe_warm::WarmPass>,
    // The world-entry UI load runs behind this cover; the reference's reveal always has the UI up.
    entry_ui_pending: Option<Res<crate::app_core::ui_flags::PendingEntryUiLoad>>,
    edges: (
        Res<State<crate::app_core::state::ClientState>>,
        MessageReader<crate::app_core::session::EnteredWorldMessage>,
        MessageReader<crate::net::WorldportMessage>,
        MessageReader<crate::net::TeleportMessage>,
        MessageReader<crate::net::LoggedOutMessage>,
        MessageReader<crate::app_core::session::DisconnectedMessage>,
        MessageReader<crate::net::CharacterLoginFailedMessage>,
        Option<Res<crate::net::PendingTransfer>>,
        Option<Res<crate::app_core::state::Roster>>,
    ),
) {
    let (
        state,
        mut entered,
        mut worldports,
        mut teleports,
        mut logouts,
        mut lost,
        mut refusals,
        transfer,
        roster,
    ) = edges;
    let (progress, focus) = (&stream.0, &stream.1);
    let now = time.elapsed_secs();
    let map_id = current_map.as_ref().map(|m| m.0);
    // The physics hold releases on the same residency signal, so the body's world is live first.
    let player_settling = player.as_ref().is_some_and(|p| p.settling);

    // --- The edges. ---
    // A glue entry (not the seamless in-world reconnect), raised on the frame the glue tears down
    // and held across the server's character load; the art comes from the roster's map.
    if entered.read().next().is_some()
        && *state.get() != crate::app_core::state::ClientState::InWorld
    {
        let map = roster.as_ref().and_then(|r| r.pending_map());
        screen.raise("world entry", true, map, now);
        // The tip rides this edge alone: the reference's setter `0x406630` has one caller, in
        // `CGlueMgr::EnterWorld`, which neither `SMSG_TRANSFER_PENDING` arm reaches.
        screen.tip_edge = Some(TipEdge::Pick);
    }
    // A portal (`SMSG_TRANSFER_PENDING`, no transport): cover now, before the server unloads us, as
    // the reference does. A transport crossing rides visibly until its worldport lands.
    if let Some(t) = transfer.as_ref().filter(|t| t.is_changed()) {
        match &t.0 {
            Some(info) if info.transport_entry.is_none() => {
                screen.raise("transfer pending", true, Some(info.map_id), now);
            }
            // Cleared with no snap in flight is `SMSG_TRANSFER_ABORTED` (a worldport lands below
            // this frame): stop waiting, and the resident old world clears the screen.
            None => screen.awaiting_snap = false,
            Some(_) => {}
        }
    }
    // A snap never re-raises a live screen ([`LoadingScreen::far_snap`]).
    for w in worldports.read() {
        if screen.far_snap(w.map_id) {
            screen.raise("worldport", false, Some(w.map_id), now);
        }
    }
    // A same-map teleport ends any awaited snap; whether it needs a screen is decided below.
    let teleported = teleports.read().next().is_some();
    if teleported {
        screen.snap_landed(None);
    }
    // Logout, a lost session or a refused login: `CharSelect` applies next frame, so cover the torn
    // down world with black (the reference's world→glue cut), and disarm a snap that will not come.
    let session_over = lost.read().any(|m| m.session_over);
    let refused = refusals.read().next().is_some();
    if logouts.read().next().is_some() || session_over || refused {
        screen.active = true;
        screen.blackout = true;
        screen.awaiting_snap = false;
        screen.ready_frames = 0;
        info!(
            "loading screen: blackout ({})",
            if session_over {
                "session lost"
            } else if refused {
                "character login refused"
            } else {
                "logout"
            }
        );
    }
    if screen.blackout && *state.get() != crate::app_core::state::ClientState::InWorld {
        // The glue is up (it renders above this root); the cover's job is done.
        screen.dismiss();
    }

    // --- Backstop: the ground under the focus is not resident and nothing raised us. In world
    // only, since behind the glue nothing loads; and only while the focus is the body, since in a
    // cinematic or free-fly residency describes the camera's tile. ---
    if !screen.active
        && !progress.focus_resident
        && focus.follows_body()
        && *state.get() == crate::app_core::state::ClientState::InWorld
    {
        // Same map by construction: the ground under the body.
        screen.raise("focus not resident", false, map_id, now);
    }

    // --- At a snap, the same test against the clear's own predicate: a teleport inside the keep
    // band lands on resident terrain while the destination's buildings may still be arriving. ---
    let body = player.as_ref().map(|p| p.pos);
    let relocated = match (teleported, screen.last_pos, body) {
        (true, Some(was), Some(now_pos)) => was.distance(now_pos) >= SNAP_LOAD_MIN_YD,
        // No previous position (the entry frame): treat it as a relocation.
        (true, _, _) => true,
        _ => false,
    };
    screen.last_pos = body;
    if relocated
        && !screen.active
        && *state.get() == crate::app_core::state::ClientState::InWorld
        && !(progress.is_ready() && progress.presentable())
    {
        screen.raise("teleport, destination not presentable", false, map_id, now);
    }

    // --- Clear, sustained a few frames. ---
    startup::drive(&mut screen, &warm, now);
    if screen.active && !screen.held && !screen.startup {
        if progress.is_ready()
            && progress.presentable()
            && !screen.awaiting_snap
            && !player_settling
            && warm.satisfied()
            && entry_ui_pending.is_none()
        {
            screen.ready_frames += 1;
            if screen.ready_frames >= CLEAR_AFTER_READY_FRAMES {
                screen.dismiss();
                info!(
                    "loading screen: cleared ({}/{} resident, {:.1}s)",
                    progress.ready,
                    progress.total,
                    now - screen.active_since
                );
            }
        } else {
            screen.ready_frames = 0;
            // Gives up (never hangs forever): (1) nothing wanted for EMPTY_WORLD_GRACE s, or (2) the cover
            // has been up loading_hard_secs(); the normal clear above is untouched.
            let nothing_wanted = progress.total == 0
                && progress.colliders_pending == 0
                && progress.merge_pending == 0
                && progress.placements_pending == 0
                && !screen.awaiting_snap;
            if nothing_wanted {
                screen.empty_since.get_or_insert(now);
            } else {
                screen.empty_since = None;
            }
            let empty_for = screen.empty_since.map_or(0.0, |t| now - t);
            if empty_for >= EMPTY_WORLD_GRACE || now - screen.active_since > loading_hard_secs() {
                warn!(
                    "loading screen: giving up after {:.1}s — {}/{} resident, nothing wanted for {:.1}s, \
                     settling={}, awaiting_snap={}",
                    now - screen.active_since,
                    progress.ready,
                    progress.total,
                    empty_for,
                    player_settling,
                    screen.awaiting_snap
                );
                screen.dismiss();
            }
            if screen.active && !screen.map_checked && now - screen.active_since > MISSING_MAP_CHECK_AFTER {
                screen.map_checked = true;
                if let (Some(map), Some(maps), Some(assets)) =
                    (screen.map.or(map_id), maps.as_ref(), assets.as_ref())
                {
                    let chain = assets.chain.lock_recover();
                    if let Err(why) =
                        map_terrain_present(map, maps.0.directory(map), |p| chain.contains(p))
                    {
                        error!(
                            "loading screen: giving up after {:.1}s — {why}",
                            now - screen.active_since
                        );
                        screen.dismiss();
                    }
                }
            }
            if screen.active
                && now - screen.active_since > WAIT_LOG_AFTER
                && now - screen.last_wait_log >= WAIT_LOG_EVERY
            {
                screen.last_wait_log = now;
                info!(
                    "loading screen: waiting {:.1}s — {}/{} resident, {} placements pending, \
                     {} colliders pending, {} merges pending, awaiting_snap={}, settling={}, \
                     warm={}, ui_pending={}",
                    now - screen.active_since,
                    progress.ready,
                    progress.total,
                    progress.placements_pending,
                    progress.colliders_pending,
                    progress.merge_pending,
                    screen.awaiting_snap,
                    player_settling,
                    warm.satisfied(),
                    entry_ui_pending.is_some(),
                );
            }
        }
    }

    // --- Visibility: under blackout only the root's black shows. ---
    if let Ok(mut vis) = root.single_mut() {
        *vis = if screen.active {
            Visibility::Visible
        } else {
            Visibility::Hidden
        };
    }
    let content_vis = if screen.blackout || screen.startup {
        Visibility::Hidden
    } else {
        Visibility::Inherited
    };
    if let Ok((_, mut vis)) = backdrop.single_mut() {
        if *vis != content_vis {
            *vis = content_vis;
        }
    }
    for mut vis in &mut bar_vis {
        if *vis != content_vis {
            *vis = content_vis;
        }
    }
    if !screen.active || screen.blackout {
        return;
    }

    // --- Backdrop art, `0x406cf0`'s gate: the map id is read once per screen to resolve the
    // texture, so a raise onto a live screen repaints nothing. ---
    if !screen.art_resolved {
        // Black, never the last screen's texture (the reference holds a null handle, no quad).
        if let Ok((mut img, _)) = backdrop.single_mut() {
            if img.color != Color::BLACK {
                img.color = Color::BLACK;
            }
        }
        if let (Some(map_id), Some(maps), Some(screens), Some(assets)) =
            (screen.map, maps.as_ref(), screens.as_ref(), assets.as_mut())
        {
            let path = maps
                .0
                .loading_screen_id(map_id)
                .and_then(|id| screens.0.path(id))
                .map(str::to_string);
            let handle = path.and_then(|path| match screen.art_cache.get(&path) {
                Some(h) => Some(h.clone()),
                None => assets.sprite_texture(&path, &mut images).inspect(|h| {
                    screen.art_cache.insert(path.clone(), h.clone());
                }),
            });
            match (handle, backdrop.single_mut()) {
                (Some(handle), Ok((mut img, _))) => {
                    img.image = handle;
                    img.color = Color::WHITE; // untint to reveal the art
                    screen.art_resolved = true;
                    info!("loading screen: backdrop for map {map_id} resolved");
                }
                // No retry: `0x406d0e` writes `-1` into the map id and `0x406cf0` returns on it.
                _ => {
                    warn!("loading screen: no backdrop for map {map_id} — plain black this load");
                    screen.map = None;
                }
            }
        }
    }

    // --- Progress bar: zero until the snap lands (residency is still the old place's). ---
    if !screen.awaiting_snap {
        screen.displayed = screen.displayed.max(progress.fraction());
    }
    let frac = screen.displayed;
    if let Ok(mut node) = fill.single_mut() {
        node.width = Val::Percent(frac * FILL_MAX_WIDTH * 100.0);
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod missing_map_tests {
    use super::map_terrain_present;

    #[test]
    fn a_map_without_its_wdt_or_row_is_named_missing() {
        assert!(
            map_terrain_present(451, Some("Lab"), |p| p == "World\\Maps\\Lab\\Lab.wdt").is_ok()
        );
        let err = map_terrain_present(901, Some("MonasteryInstances"), |_| false).unwrap_err();
        assert!(err.contains("MonasteryInstances.wdt"), "{err}");
        assert!(map_terrain_present(7, None, |_| true)
            .unwrap_err()
            .contains("no Map.dbc row"));
    }
}
