//! `WRATHPLUS_UNIT_ANIM=<unit_anim.json>`: which of our models move on WoW animation (interim, user decision
//! 2026-12-09) and which on our own clips. Rows (mmo-bevy-lab `assets/data/unit_anim.json`):
//! `{"own": "gen/bramble_wolf.glb", "wow": "gen/wow/bramble_wolf.glb", "anim": "wow", "mode": "fit"}`.
//! `anim` is the per-unit flag: `"wow"` (default) or `"own"` (our clips, the file as it was).
//! `mode: "fit"` swaps the whole file (our mesh rebuilt on a WoW skeleton); `mode: "clips"` keeps the model and
//! takes only the clips from `wow` (same joints, WoW motion baked onto them). Unset or unlisted: nothing changes.

use std::collections::HashMap;
use std::sync::OnceLock;

const ENV: &str = "WRATHPLUS_UNIT_ANIM";

#[derive(serde::Deserialize)]
struct Row {
    own: String,
    wow: String,
    #[serde(default = "wow")]
    anim: String,
    #[serde(default)]
    mode: String,
}

#[derive(serde::Deserialize)]
struct File {
    units: Vec<Row>,
}

fn wow() -> String {
    "wow".into()
}

/// own file -> (wow file, whole-file swap)
fn table() -> &'static HashMap<String, (String, bool)> {
    static T: OnceLock<HashMap<String, (String, bool)>> = OnceLock::new();
    T.get_or_init(|| {
        let Ok(path) = std::env::var(ENV) else {
            return HashMap::new();
        };
        match std::fs::read_to_string(&path)
            .map_err(|e| e.to_string())
            .and_then(|s| serde_json::from_str::<File>(&s).map_err(|e| e.to_string()))
        {
            Ok(f) => parse(f),
            Err(e) => {
                bevy::log::error!("DATA REJECTED: {path}: {e}");
                HashMap::new()
            }
        }
    })
}

fn parse(f: File) -> HashMap<String, (String, bool)> {
    f.units
        .into_iter()
        .filter(|r| r.anim == "wow" && !r.wow.is_empty())
        .map(|r| (r.own, (r.wow, r.mode != "clips")))
        .collect()
}

fn lookup(src: &str, whole: bool) -> Option<String> {
    let body = src.strip_prefix("custom://")?;
    let (w, swap) = table().get(body)?;
    (*swap == whole).then(|| format!("custom://{w}"))
}

/// The file a unit is drawn from: the WoW-skeleton rebuild for a `fit` row on WoW animation, else `src`.
pub(crate) fn model(src: String) -> String {
    lookup(&src, true).unwrap_or(src)
}

/// The file a follower's clips come from: the WoW clips for a `clips` row on WoW animation, else `src`.
pub(crate) fn clips(src: &str) -> String {
    lookup(src, false).unwrap_or_else(|| src.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flag_picks_the_file() {
        let f: File = serde_json::from_str(
            r#"{"units": [
            {"own": "gen/a.glb", "wow": "gen/wow/a.glb", "mode": "fit"},
            {"own": "gen/b.glb", "wow": "gen/wow/b.glb", "anim": "own", "mode": "fit"},
            {"own": "gen/hero/h.glb", "wow": "gen/wow/h.glb", "mode": "clips"}]}"#,
        )
        .unwrap();
        let t = parse(f);
        assert_eq!(t.get("gen/a.glb"), Some(&("gen/wow/a.glb".to_string(), true)));
        assert!(!t.contains_key("gen/b.glb"));
        assert_eq!(t.get("gen/hero/h.glb"), Some(&("gen/wow/h.glb".to_string(), false)));
    }
}
