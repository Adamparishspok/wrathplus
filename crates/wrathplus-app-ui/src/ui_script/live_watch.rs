//! Development live reload of the UI Lua (`LAB_LIVE_RELOAD=1`; absent in every shipped run).
//!
//! Watches the UI source folder (`LAB_LIVE_SRC`, served as `Interface/FrameXML` by
//! `wrathplus_app_world::experience`) and the loose `lab-ui` pack folder the chain resolves the
//! toc to, and queues the same `ReloadUI` rebuild `/reload` runs when a file in either changes.
//! The VM re-reads every file through the chain on that rebuild, so the edit shows in the running
//! client with no relaunch. A change burst (an editor's save plus the generator's copy) settles for
//! 0.4 s first, so one save is one rebuild.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use bevy::prelude::*;
use wrathplus_assets::{LockRecover, WorldAssets};

use super::UiScript;

pub(super) struct LiveUiWatchPlugin;

impl Plugin for LiveUiWatchPlugin {
    fn build(&self, app: &mut App) {
        if std::env::var_os("LAB_LIVE_RELOAD").is_none() {
            return;
        }
        info!("live reload: watching the UI Lua (LAB_LIVE_RELOAD)");
        app.add_systems(Update, watch_ui);
    }
}

#[derive(Default)]
struct State {
    files: HashMap<PathBuf, SystemTime>,
    primed: bool,
    since_poll: f32,
    /// Seconds since the last observed change; a rebuild fires once it passes the settle time.
    settling: Option<f32>,
}

fn scan(dir: &Path, out: &mut HashMap<PathBuf, SystemTime>) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let p = e.path();
        let Ok(m) = e.metadata() else { continue };
        if m.is_dir() {
            scan(&p, out);
        } else if matches!(
            p.extension().and_then(|x| x.to_str()),
            Some("lua" | "xml" | "toc")
        ) {
            if let Ok(t) = m.modified() {
                out.insert(p, t);
            }
        }
    }
}

fn watch_ui(
    time: Res<Time<Real>>,
    mut st: Local<State>,
    assets: Option<Res<WorldAssets>>,
    script: Option<NonSendMut<UiScript>>,
) {
    let dt = time.delta_secs();
    st.since_poll += dt;
    if let Some(s) = st.settling.as_mut() {
        *s += dt;
    }
    if st.since_poll >= 0.25 {
        st.since_poll = 0.0;
        let mut dirs: Vec<PathBuf> = Vec::new();
        if let Some(src) = std::env::var_os("LAB_LIVE_SRC") {
            dirs.push(PathBuf::from(src));
        }
        if let Some(assets) = assets.as_ref() {
            let chain = assets.chain.lock_recover();
            if let Some(toc) = chain.override_path("Interface/FrameXML/FrameXML.toc") {
                if let Some(parent) = toc.parent() {
                    dirs.push(parent.to_path_buf());
                }
            }
        }
        let mut now = HashMap::new();
        for d in &dirs {
            scan(d, &mut now);
        }
        if st.primed && now != st.files {
            st.settling = Some(0.0);
        }
        st.files = now;
        st.primed = true;
    }
    if st.settling.is_some_and(|s| s >= 0.4) {
        st.settling = None;
        if let Some(mut script) = script {
            info!("live reload: UI files changed, rebuilding the interface");
            script.queue_session_request(wrathplus_ui::script::SessionRequest::ReloadUi);
        }
    }
}
