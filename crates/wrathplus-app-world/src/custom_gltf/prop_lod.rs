//! Lower-detail levels of placed props (rocks, walls, fences, bushes, small buildings and the like), and the `.opt.glb`
//! runtime copies that carry them (ECO7 and ECO8; `tools/model_opt.py` makes both, `docs/SHARED-TODO.md` has the board line).
//!
//! * `X.opt.glb` beside `X.glb`: scene 0 is the model as it is, scenes 1 and 2 are meshoptimizer-simplified levels sharing the
//!   file's materials and textures, and every texture is KTX2 BC7 with mips (a quarter of the GPU memory, no CPU decode or mip
//!   build). [`opt_model`] returns the copy's path when it exists, else the original; `WOW_OPT_MODELS=0` ignores the copies.
//! * `gen/props_lod/lod.json` lists, per model, its triangle counts per level and its size. A layout prop of such a model is
//!   streamed here instead of spawned at map entry: level 0 (the whole prop: colliders, flames, everything) near, level 1
//!   (just the drawn scene) mid range, level 2 far, nothing past the model's cull distance. Entering a level's range spawns it;
//!   the level it replaces goes once the new one's scene is in, so there is no frame without the prop. 10 yd of hysteresis.
//!
//! Why not Bevy's `VisibilityRange` crossfade: `VisibleEntityRanges` numbers only the first 32 cameras in the world and the UI's
//! inactive model-preview cameras (about 63) fill that table, so every ranged entity reads as out of range (the same finding as
//! `tree_lod.rs`, `docs/tree-lod-plan.md`). Streaming by our own distance does the job and also drops the far levels' entities.
//!
//! Levels swap without a dither: the simplifier's error bound is small at the distances used.

use std::collections::HashMap;

use bevy::prelude::*;
use wrathplus_assets::coords::wow_to_bevy;
use wrathplus_world::view::WorldCamera;

use super::{spawn_prop_level, Layout, LoadedLayout, Prop};

/// Scenes spawned per frame at most.
const SPAWN_BUDGET: usize = 96;
const HYSTERESIS: f32 = 10.0;

fn enabled() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("WOW_OPT_MODELS").as_deref() != Ok("0"))
}

#[derive(serde::Deserialize)]
struct Entry {
    /// Triangles of level 0, 1 (and 2 when present).
    tris: Vec<u32>,
    /// Largest side of the model's bounds at scale 1.
    size: f32,
}

fn table() -> &'static HashMap<String, Entry> {
    static T: std::sync::OnceLock<HashMap<String, Entry>> = std::sync::OnceLock::new();
    T.get_or_init(|| {
        if !enabled() {
            return HashMap::new();
        }
        let Some(root) = super::custom_root() else { return HashMap::new() };
        let t: HashMap<String, Entry> = std::fs::read(root.join("gen/props_lod/lod.json"))
            .ok()
            .and_then(|b| serde_json::from_slice(&b).map_err(|e| error!("prop_lod: lod.json: {e}")).ok())
            .unwrap_or_default();
        if !t.is_empty() {
            info!("prop_lod: {} models with lower-detail levels", t.len());
        }
        t
    })
}

/// The model path to load: its `.opt.glb` copy when there is one, else `model` itself.
pub(super) fn opt_model(model: &str) -> String {
    static CACHE: std::sync::Mutex<Option<HashMap<String, String>>> = std::sync::Mutex::new(None);
    if !enabled() || !model.ends_with(".glb") || model.ends_with(".opt.glb") {
        return model.to_owned();
    }
    let mut guard = CACHE.lock().unwrap();
    let cache = guard.get_or_insert_with(HashMap::new);
    if let Some(s) = cache.get(model) {
        return s.clone();
    }
    let opt = format!("{}.opt.glb", &model[..model.len() - 4]);
    // only a copy at least as new as its original (a model edited since `tools/model_opt.py` ran is loaded as it is)
    let there = super::custom_root().is_some_and(|r| {
        let (o, m) = (r.join(&opt).metadata().and_then(|m| m.modified()), r.join(model).metadata().and_then(|m| m.modified()));
        matches!((o, m), (Ok(o), Ok(m)) if o >= m)
    });
    let out = if there { opt } else { model.to_owned() };
    cache.insert(model.to_owned(), out.clone());
    out
}

/// Kinds that keep their one full entity (interiors, ambient animals, gameplay objects).
fn keeps_whole(p: &Prop, layout: &Layout) -> bool {
    matches!(p.kind.as_str(), "ambient" | "building" | "flame" | "camp")
        || p.room.is_some()
        || p.model.is_empty()
        || layout.flames.contains_key(p.flame.as_deref().unwrap_or(&p.model))
}

/// Props this module streams: a model with lower-detail levels, not a tree or ground clutter (`tree_lod`) and not one of
/// the kinds that keep their one entity.
pub(super) fn streams(p: &Prop, layout: &Layout) -> bool {
    enabled() && table().contains_key(&p.model) && !keeps_whole(p, layout)
}

/// The streamed props of the map the player is on, set by `place_props` at every map change.
#[derive(Resource)]
pub(super) struct PropLodProps {
    generation: u32,
    props: Vec<Prop>,
}

impl PropLodProps {
    pub(super) fn new(props: Vec<Prop>) -> Self {
        static GEN: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(1);
        Self { generation: GEN.fetch_add(1, std::sync::atomic::Ordering::Relaxed), props }
    }
}

struct Streamed {
    prop: Prop,
    pos: Vec3,
    /// Distance ends: level 0 out to `r[0]`, level 1 to `r[1]`, level 2 (or the last level) to `r[2]`, then nothing.
    r: [f32; 3],
    /// Levels the model has (2 or 3), and their triangles.
    levels: u8,
    tris: [u32; 3],
    ents: [Option<Entity>; 3],
}

#[derive(Default)]
pub(super) struct State {
    generation: u32,
    props: Vec<Streamed>,
}

/// Live entities per level, for [`prop_lod_stat`].
#[derive(Resource, Default)]
pub(crate) struct PropLodCounts {
    live: [u32; 3],
    /// Triangles of the live levels, and what the same props would cost all at level 0.
    tris: u64,
    tris_full: u64,
}

/// Level for distance `d`, preferring `cur` within the hysteresis; None past the cull distance.
fn level_for(s: &Streamed, d: f32, cur: Option<u8>) -> Option<u8> {
    let last = s.levels - 1;
    let end = |l: u8| -> f32 {
        // the end of level l's band
        match l {
            0 => s.r[0],
            1 if s.levels == 2 => s.r[2],
            1 => s.r[1],
            _ => s.r[2],
        }
    };
    let grow = |l: u8| if cur == Some(l) { HYSTERESIS } else { 0.0 };
    for l in 0..=last {
        if d < end(l) + grow(l) {
            return Some(l);
        }
    }
    None
}

fn build(st: &mut State, lod: &PropLodProps) {
    st.generation = lod.generation;
    st.props.clear();
    let t = table();
    for p in &lod.props {
        let Some(e) = t.get(&p.model) else { continue };
        let s = (e.size * p.scale.abs()).max(0.05);
        let r0 = (s * 12.0).clamp(30.0, 150.0);
        let r1 = (s * 28.0).clamp(r0 + 30.0, 300.0);
        // big things (cliff pieces, walls, houses) stay out to the far plane; small ones go out of draw range
        let r2 = if s >= 12.0 { 2000.0 } else { (s * 80.0).clamp(r1 + 60.0, 900.0) };
        st.props.push(Streamed {
            prop: p.clone(),
            pos: wow_to_bevy(p.pos),
            r: [r0, r1, r2],
            levels: e.tris.len().clamp(2, 3) as u8,
            tris: [e.tris[0], e.tris.get(1).copied().unwrap_or(0), e.tris.get(2).copied().unwrap_or(0)],
            ents: [None; 3],
        });
    }
    info!("prop_lod: {} props streamed in levels", st.props.len());
}

pub(super) fn stream_prop_lod(
    mut commands: Commands,
    mut st: Local<State>,
    lod: Option<Res<PropLodProps>>,
    layout: Option<Res<LoadedLayout>>,
    camera: Query<&GlobalTransform, With<WorldCamera>>,
    assets: Res<AssetServer>,
    ready: Query<(), With<Children>>,
    mut live: ResMut<PropLodCounts>,
) {
    let (Some(lod), Some(layout), Ok(cam)) = (lod, layout, camera.single()) else { return };
    if st.generation != lod.generation {
        // place_props despawned every PlacedProp on the map change, our levels included
        build(&mut st, &lod);
    }
    let eye = cam.translation();
    let mut budget = SPAWN_BUDGET;
    let st = &mut *st;
    let mut counts = [0u32; 3];
    let (mut tris, mut tris_full) = (0u64, 0u64);
    for s in &mut st.props {
        let d = s.pos.distance(eye);
        let cur = s.ents.iter().position(|e| e.is_some()).map(|i| i as u8);
        // the level it is in now, if two are live (a swap in progress), the newer one
        let cur = s.ents.iter().enumerate().rev().find(|(_, e)| e.is_some()).map(|(i, _)| i as u8).or(cur);
        match level_for(s, d, cur) {
            None => {
                for e in s.ents.iter_mut().filter_map(Option::take) {
                    commands.entity(e).try_despawn();
                }
            }
            Some(want) => {
                let w = want as usize;
                if s.ents[w].is_none() && budget > 0 {
                    budget -= 1;
                    s.ents[w] = Some(spawn_prop_level(&mut commands, &assets, &layout.0, &s.prop, want));
                }
                // the old level goes once the new one's scene is in
                if s.ents[w].is_some_and(|e| ready.contains(e)) {
                    for (i, slot) in s.ents.iter_mut().enumerate() {
                        if i != w {
                            if let Some(e) = slot.take() {
                                commands.entity(e).try_despawn();
                            }
                        }
                    }
                }
            }
        }
        // what is drawn: the newest live level (a swap holds two for a frame or two)
        if let Some(i) = s.ents.iter().rposition(|e| e.is_some()) {
            counts[i] += 1;
            tris += s.tris[i] as u64;
            tris_full += s.tris[0] as u64;
        }
    }
    *live = PropLodCounts { live: counts, tris, tris_full };
}

/// A line every 5 s for proof runs: live prop entities per level and the triangles they cost against all-level-0 (`PROPLOD_STAT`).
pub(super) fn prop_lod_stat(time: Res<Time>, mut at: Local<f32>, live: Res<PropLodCounts>) {
    let now = time.elapsed_secs();
    if now - *at < 5.0 || live.live == [0, 0, 0] {
        return;
    }
    *at = now;
    info!(
        "PROPLOD_STAT l0={} l1={} l2={} tris={} tris_all_l0={} ({:.0}%)",
        live.live[0],
        live.live[1],
        live.live[2],
        live.tris,
        live.tris_full,
        100.0 * live.tris as f64 / live.tris_full.max(1) as f64
    );
}
