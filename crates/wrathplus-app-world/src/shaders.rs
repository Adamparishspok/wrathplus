//! The game's five WGSL shaders, embedded in the binary. Registered from the root of `src/`: the
//! macro does not normalize paths, so a call from a submodule would bake its directory into the
//! served path.

use bevy::prelude::*;

/// The served paths, `embedded://<this crate>/shaders/…`. The crate is the compiler's name for the
/// one this file is built in, so moving it to another crate (the crate split) keeps every path right.
macro_rules! served {
    ($file:literal) => {
        concat!("embedded://", env!("CARGO_CRATE_NAME"), "/shaders/", $file)
    };
}
pub(crate) const UI_QUAD: &str = served!("ui_quad.wesl");
pub const UI_ADD: &str = served!("ui_add.wesl");
pub const UI_GAMMA: &str = served!("ui_gamma.wesl");
pub const UI_NODE_GAMMA: &str = served!("ui_node_gamma.wesl");
pub const UI_SLICE_GAMMA: &str = served!("ui_slice_gamma.wesl");

/// Register the five shaders at their served paths; added after `DefaultPlugins` creates the
/// registry it fills.
pub fn plugin(app: &mut App) {
    bevy::asset::embedded_asset!(app, "shaders/ui_quad.wesl");
    bevy::asset::embedded_asset!(app, "shaders/ui_add.wesl");
    bevy::asset::embedded_asset!(app, "shaders/ui_gamma.wesl");
    bevy::asset::embedded_asset!(app, "shaders/ui_node_gamma.wesl");
    bevy::asset::embedded_asset!(app, "shaders/ui_slice_gamma.wesl");
}

#[cfg(test)]
mod tests {
    use bevy::asset::io::AssetSourceId;
    use bevy::prelude::*;

    /// Reads every file in the directory back from its embedded path.
    #[test]
    fn every_game_shader_answers_at_its_embedded_path() {
        let mut app = App::new();
        app.add_plugins(bevy::asset::AssetPlugin::default());
        app.add_plugins(super::plugin);
        let server = app.world().resource::<AssetServer>();
        let source = server.get_source(AssetSourceId::from("embedded")).unwrap();

        let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/src/shaders");
        let mut found = 0;
        for entry in std::fs::read_dir(dir).unwrap() {
            let name = entry.unwrap().file_name().to_string_lossy().into_owned();
            if !name.ends_with(".wesl") {
                continue;
            }
            found += 1;
            let path = format!("{}/shaders/{name}", env!("CARGO_CRATE_NAME"));
            let read = bevy::tasks::block_on(async {
                source.reader().read(std::path::Path::new(&path)).await
            });
            assert!(
                read.is_ok(),
                "embedded://{path} does not resolve — {name} is on disk but not registered in \
                 `shaders::plugin`, or was registered from a file that is not directly under src/"
            );
        }
        assert_eq!(found, 5, "the game's shader set changed size");
        // The paths the materials and pipelines load resolve too.
        for served in [
            super::UI_QUAD,
            super::UI_ADD,
            super::UI_GAMMA,
            super::UI_NODE_GAMMA,
            super::UI_SLICE_GAMMA,
        ] {
            let path = served.strip_prefix("embedded://").unwrap();
            let read = bevy::tasks::block_on(async {
                source.reader().read(std::path::Path::new(path)).await
            });
            assert!(read.is_ok(), "{served} does not resolve");
        }
    }
}
