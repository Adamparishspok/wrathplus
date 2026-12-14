//! Client experience, independent of the installed data and wire dialect.
//!
//! Classic is the eval default. Plus features are queried here, not through environment checks
//! in individual systems. Profile/feature setters also provide the runtime switch seam.

use std::collections::BTreeMap;
use std::path::Path;

use bevy::prelude::*;
use serde::{Deserialize, Serialize};

#[path = "experience_persist.rs"]
mod persist;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Profile {
    #[default]
    Classic,
    Plus,
}

/// The closed, typed feature registry. Add a feature here before any consumer opts into it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Feature {
    AssetOverrides,
    Shadows,
    Fog,
    Bloom,
    ToneMapping,
    ColourGrading,
    ReadableText,
    AmbientOcclusion,
    /// A linear HDR world frame (`ModernLighting::linear_hdr`); opt-in, off by default in Plus.
    LinearHdr,
}

impl Feature {
    pub const ALL: [Self; 9] = [
        Self::AssetOverrides,
        Self::Shadows,
        Self::Fog,
        Self::Bloom,
        Self::ToneMapping,
        Self::ColourGrading,
        Self::ReadableText,
        Self::AmbientOcclusion,
        Self::LinearHdr,
    ];

    pub const fn plus_default(self) -> bool {
        !matches!(
            self,
            Self::ReadableText | Self::AmbientOcclusion | Self::LinearHdr
        )
    }

    /// The config spelling (`[experience.features]` keys).
    pub const fn name(self) -> &'static str {
        match self {
            Self::AssetOverrides => "asset_overrides",
            Self::Shadows => "shadows",
            Self::Fog => "fog",
            Self::Bloom => "bloom",
            Self::ToneMapping => "tone_mapping",
            Self::ColourGrading => "colour_grading",
            Self::ReadableText => "readable_text",
            Self::AmbientOcclusion => "ambient_occlusion",
            Self::LinearHdr => "linear_hdr",
        }
    }

    /// Human-readable label for settings UI.
    pub const fn label(self) -> &'static str {
        match self {
            Self::AssetOverrides => "Mod / Asset Packs",
            Self::Shadows => "Dynamic Shadows",
            Self::Fog => "Atmospheric Fog",
            Self::Bloom => "Highlight Bloom",
            Self::ToneMapping => "Filmic Tone Mapping",
            Self::ColourGrading => "Colour Grading",
            Self::ReadableText => "Readable Chat Text (16 pt min)",
            Self::AmbientOcclusion => "Ambient Occlusion (SSAO)",
            Self::LinearHdr => "Linear HDR Frame",
        }
    }

    /// Look up a feature by its config name (case-insensitive).
    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|f| f.name().eq_ignore_ascii_case(name))
    }

    /// Fixed at boot: packs mount once and AO latches the startup antialiasing.
    pub const fn boot_only(self) -> bool {
        matches!(self, Self::AssetOverrides | Self::AmbientOcclusion)
    }
}

/// `[experience]` in the same config.toml as `[cvars]`. Pack order is ascending priority.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct ExperienceConfig {
    pub profile: Profile,
    pub features: BTreeMap<Feature, bool>,
    pub packs: Vec<String>,
    pub allow_classic_overrides: bool,
}

#[derive(Resource, Clone, Debug, Default)]
pub struct Experience {
    config: ExperienceConfig,
}

/// The state folder a studio capture (`WOW_STUDIO`, scripts/studio.sh) reads its pack list and packs from. Captures are
/// otherwise hermetic (`local_state::home()` is `None`); the studio renders the game's own art, so it needs the packs, and
/// only reads them. `None` in a player build and in every other run.
fn studio_home() -> Option<std::path::PathBuf> {
    if !crate::run_mode::dev_affordances() || std::env::var_os("WOW_STUDIO").is_none() {
        return None;
    }
    std::env::var_os("WRATHPLUS_HOME").map(Into::into)
}

/// `LAB_HOME_BASE`: the read-only shared home a dev overlay home reads its packs from; `None` in a player build.
fn overlay_base() -> Option<std::path::PathBuf> {
    if !crate::run_mode::dev_affordances() {
        return None;
    }
    std::env::var_os("LAB_HOME_BASE").map(Into::into).filter(|p: &std::path::PathBuf| p.is_dir())
}

impl Experience {
    fn resolve(mut config: ExperienceConfig, env: Option<&str>) -> Result<Self, String> {
        if let Some(env) = env {
            config.profile = match env {
                "classic" => Profile::Classic,
                "plus" => Profile::Plus,
                _ => {
                    return Err(format!(
                        "invalid WOW_EXPERIENCE={env:?}; expected classic|plus"
                    ))
                }
            };
        }
        Ok(Self { config })
    }

    pub fn profile(&self) -> Profile {
        self.config.profile
    }

    pub fn set_profile(&mut self, profile: Profile) {
        self.config.profile = profile;
    }

    pub fn set_feature(&mut self, feature: Feature, enabled: bool) {
        self.config.features.insert(feature, enabled);
    }

    /// The configured toggle value for `feature` (ignoring the Classic profile mask), falling back
    /// to `feature.plus_default()` when unset.
    pub fn configured_feature(&self, feature: Feature) -> bool {
        self.config
            .features
            .get(&feature)
            .copied()
            .unwrap_or(feature.plus_default())
    }

    pub fn allow_classic_overrides(&self) -> bool {
        self.config.allow_classic_overrides
    }

    pub fn set_allow_classic_overrides(&mut self, allow: bool) {
        self.config.allow_classic_overrides = allow;
    }

    pub fn set_packs(&mut self, packs: Vec<String>) {
        self.config.packs = packs;
    }

    pub fn reset_defaults(&mut self) {
        self.config = ExperienceConfig::default();
    }

    /// Persist `[experience]` to the active local `config.toml`, if persistence is enabled.
    pub fn save(&self) -> anyhow::Result<()> {
        let Some(path) = crate::local_state::config_path() else {
            return Ok(());
        };
        self.save_to_path(&path)
    }

    /// Persist `[experience]` to an explicit `config.toml` path, preserving other tables.
    pub fn save_to_path(&self, path: &Path) -> anyhow::Result<()> {
        persist::save_to_path(&self.config, path)
    }

    pub fn enabled(&self, feature: Feature) -> bool {
        if self.profile() == Profile::Classic {
            // Only this explicit opt-in can bypass the Classic mask; graphics never can.
            return feature == Feature::AssetOverrides
                && self.config.allow_classic_overrides
                && self.config.features.get(&feature).copied().unwrap_or(true);
        }
        self.config
            .features
            .get(&feature)
            .copied()
            .unwrap_or(feature.plus_default())
    }

    /// Only boot resolves packs; ordinary archive opens and test harnesses never enable them.
    pub fn asset_overrides(&self) -> anyhow::Result<wrathplus_formats::AssetOverrides> {
        if !self.enabled(Feature::AssetOverrides) || self.packs().is_empty() {
            return Ok(Default::default());
        }
        let home = crate::local_state::home()
            .or_else(studio_home)
            .ok_or_else(|| anyhow::anyhow!("packs require a local state home"))?;
        let mut roots = Vec::new();
        for pack in self.packs() {
            anyhow::ensure!(
                !pack.is_empty() && pack != "." && pack != ".." && !pack.contains(['/', '\\', ':']),
                "invalid pack name {pack:?}"
            );
            let own = home.join("mods").join(pack);
            // Dev overlay home (`LAB_HOME_BASE=<shared home>`, scripts/overlay-home.sh): the shared home's pack is the base
            // and this home's own pack folder, if it has one, lays its files over it (later roots win). A player build
            // (no `dev` feature) never reads the variable.
            match overlay_base() {
                Some(base) => {
                    let shared = base.join("mods").join(pack);
                    if shared != own && shared.is_dir() {
                        roots.push(shared);
                    }
                    if own.is_dir() {
                        roots.push(own);
                    }
                }
                None => roots.push(own),
            }
        }
        let overrides = wrathplus_formats::AssetOverrides::from_roots(roots)?;
        Ok(live_source_dirs(overrides))
    }

    pub fn packs(&self) -> &[String] {
        &self.config.packs
    }

    /// The runtime switch's grammar, session-only (the boot config is never rewritten):
    /// no argument prints the state; `classic`/`plus` sets the profile; `<feature> on|off` sets
    /// one feature. Returns the console lines.
    pub fn command(&mut self, args: &str) -> Vec<String> {
        let words: Vec<&str> = args.split_whitespace().collect();
        match words.as_slice() {
            [] => {}
            [profile] if profile.eq_ignore_ascii_case("classic") => {
                self.set_profile(Profile::Classic)
            }
            [profile] if profile.eq_ignore_ascii_case("plus") => self.set_profile(Profile::Plus),
            [name, value] => {
                let Some(feature) = Feature::ALL
                    .into_iter()
                    .find(|f| f.name().eq_ignore_ascii_case(name))
                else {
                    return vec![format!("experience: unknown feature {name:?}")];
                };
                let enabled = match value.to_ascii_lowercase().as_str() {
                    "on" | "1" | "true" => true,
                    "off" | "0" | "false" => false,
                    _ => return vec![format!("experience: expected on|off, got {value:?}")],
                };
                self.set_feature(feature, enabled);
            }
            _ => {
                return vec![
                    "experience: usage: experience [classic|plus] | experience <feature> on|off"
                        .to_string(),
                ]
            }
        }
        self.status()
    }

    /// The profile, then each feature's effective state.
    fn status(&self) -> Vec<String> {
        let mut lines = vec![format!(
            "experience: {} (session only)",
            match self.profile() {
                Profile::Classic => "classic",
                Profile::Plus => "plus",
            }
        )];
        lines.extend(Feature::ALL.into_iter().map(|f| {
            format!(
                "  {}: {}{}",
                f.name(),
                if self.enabled(f) { "on" } else { "off" },
                if f.boot_only() {
                    " (fixed at startup)"
                } else {
                    ""
                }
            )
        }));
        lines
    }
}

/// Resolve before asset sources/plugins build. Captures skip persistent config via config_path.
pub fn boot() -> Experience {
    let config = crate::local_state::config_path()
        .or_else(|| studio_home().map(|h| h.join("config.toml")))
        .and_then(|path| std::fs::read_to_string(path).ok())
        .map(|text| config_from_text(&text))
        .transpose()
        .unwrap_or_else(|error| {
            eprintln!("experience: {error} — running on defaults");
            None
        })
        .unwrap_or_default();
    Experience::resolve(config, std::env::var("WOW_EXPERIENCE").ok().as_deref())
        .expect("valid explicit WOW_EXPERIENCE configuration")
}

fn config_from_text(text: &str) -> Result<ExperienceConfig, toml::de::Error> {
    #[derive(Deserialize)]
    struct Config {
        #[serde(default)]
        experience: ExperienceConfig,
    }
    toml::from_str::<Config>(text).map(|config| config.experience)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classic_masks_every_plus_feature_even_explicit_true() {
        let mut experience = Experience::default();
        for feature in Feature::ALL {
            assert!(!experience.enabled(feature));
            experience.set_feature(feature, true);
            assert!(!experience.enabled(feature));
        }
    }

    #[test]
    fn plus_defaults_and_runtime_switch() {
        let mut experience = Experience::default();
        experience.set_profile(Profile::Plus);
        for feature in Feature::ALL {
            assert_eq!(experience.enabled(feature), feature.plus_default());
            experience.set_feature(feature, false);
            assert!(!experience.enabled(feature));
        }
        experience.set_feature(Feature::Bloom, true);
        assert!(experience.enabled(Feature::Bloom));
        experience.set_profile(Profile::Classic);
        assert!(!experience.enabled(Feature::Bloom));
    }

    #[test]
    fn config_and_env_are_orthogonal_to_data_dialect() {
        let config = config_from_text(
            "[cvars]\nFarclip = '500'\n[experience]\nprofile = 'plus'\npacks = ['art']\n[experience.features]\nbloom = false\n",
        ).unwrap();
        let experience = Experience::resolve(config.clone(), None).unwrap();
        assert_eq!(experience.profile(), Profile::Plus);
        assert!(!experience.enabled(Feature::Bloom));
        assert_eq!(experience.packs(), &["art"]);
        let classic = Experience::resolve(config, Some("classic")).unwrap();
        assert!(Feature::ALL
            .into_iter()
            .all(|feature| !classic.enabled(feature)));
        assert!(Experience::resolve(ExperienceConfig::default(), Some("wrath")).is_err());
    }

    #[test]
    fn only_explicit_classic_asset_permission_bypasses_mask() {
        let mut config = ExperienceConfig {
            allow_classic_overrides: true,
            ..default()
        };
        let experience = Experience::resolve(config.clone(), None).unwrap();
        assert!(experience.enabled(Feature::AssetOverrides));
        for feature in Feature::ALL
            .into_iter()
            .filter(|f| *f != Feature::AssetOverrides)
        {
            assert!(!experience.enabled(feature));
        }
        config.features.insert(Feature::AssetOverrides, false);
        assert!(!Experience::resolve(config, None)
            .unwrap()
            .enabled(Feature::AssetOverrides));
    }

    #[test]
    fn unknown_features_are_rejected_and_missing_table_is_classic() {
        assert_eq!(
            config_from_text("[cvars]\n").unwrap(),
            ExperienceConfig::default()
        );
        assert!(config_from_text("[experience.features]\nboloom = true\n").is_err());
    }
}

/// The `experience` console command body ([`Experience::command`]); dev builds register it.
pub fn console_command(world: &mut World, args: &str) -> Vec<String> {
    match world.get_resource_mut::<Experience>() {
        Some(mut experience) => experience.command(args),
        None => vec!["experience: not available".to_string()],
    }
}

/// Publish after runtime profile setters and before the renderer's PostUpdate light pack.
pub fn sync_lighting(
    experience: Res<Experience>,
    mut lighting: ResMut<wrathplus_world::modern_lighting::ModernLighting>,
) {
    let resolved = lighting_policy(&experience);
    if *lighting != resolved {
        *lighting = resolved;
    }
}

fn lighting_policy(experience: &Experience) -> wrathplus_world::modern_lighting::ModernLighting {
    wrathplus_world::modern_lighting::ModernLighting {
        shadows: experience.enabled(Feature::Shadows),
        fog: experience.enabled(Feature::Fog),
        bloom: experience.enabled(Feature::Bloom),
        tone_mapping: experience.enabled(Feature::ToneMapping),
        colour_grading: experience.enabled(Feature::ColourGrading),
        linear_hdr: experience.enabled(Feature::LinearHdr),
    }
}

#[cfg(test)]
mod lighting_tests {
    use super::*;
    #[test]
    fn runtime_profile_switch_restores_classic_renderer_policy() {
        let mut experience = Experience::default();
        assert_eq!(lighting_policy(&experience), Default::default());
        experience.set_profile(Profile::Plus);
        assert!(lighting_policy(&experience).post_process());
        assert!(lighting_policy(&experience).fog);
        assert!(lighting_policy(&experience).shadows);
        experience.set_feature(Feature::Shadows, false);
        assert!(!lighting_policy(&experience).shadows);
        assert!(lighting_policy(&experience).fog);
        experience.set_feature(Feature::Shadows, true);
        experience.set_feature(Feature::Bloom, false);
        assert!(!lighting_policy(&experience).bloom);
        assert!(lighting_policy(&experience).tone_mapping);
        experience.set_profile(Profile::Classic);
        assert_eq!(lighting_policy(&experience), Default::default());
    }
}

/// Development only: `LAB_LIVE_RELOAD=1` with `LAB_LIVE_SRC=<repo>/assets/ui` serves the loose UI Lua
/// straight from the source folder (as `Interface/FrameXML/<file>`), so a `/reload` reads the edit
/// with no pack copy. Unset in every shipped build and by every launcher, so packs stay the only source.
fn live_source_dirs(
    overrides: wrathplus_formats::AssetOverrides,
) -> wrathplus_formats::AssetOverrides {
    if std::env::var_os("LAB_LIVE_RELOAD").is_none() {
        return overrides;
    }
    let Some(dir) = std::env::var_os("LAB_LIVE_SRC") else {
        return overrides;
    };
    let dir = std::path::PathBuf::from(dir);
    info!("live reload: UI source {} served as Interface/FrameXML", dir.display());
    // Files the pack generates from data: the source folder's copies (if any) must not shadow them.
    overrides.with_live_dir(
        "Interface/FrameXML",
        &dir,
        &[
            "LabArt.lua",
            "EncounterData.lua",
            "QuestData.lua",
            "GuideData.lua",
            "GlobalStrings.lua",
            "Constants.lua",
            "FrameXML.toc",
        ],
    )
}
