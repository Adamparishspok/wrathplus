//! A small public face on the AddOns data layer (installed folder scan + per-character enable files),
//! for front ends that draw their own AddOns panel (the lab's camp). Persistence is the stock one:
//! `wrathplus-config/addons/<Realm>-<Char>.txt`, which world entry reads.

use crate::ui_script::addons::{self, EnableStore, InstalledAddOn};

pub struct AddonRow {
    pub name: String,
    pub title: String,
    pub notes: String,
    pub enabled: bool,
}

pub struct AddonList {
    list: Vec<InstalledAddOn>,
    store: EnableStore,
    chars: Vec<String>,
}

impl AddonList {
    pub fn open(realm: &str, chars: Vec<String>) -> Self {
        Self { list: addons::installed_rows(), store: EnableStore::load(realm, &chars), chars }
    }

    /// Rows as `who` sees them; `None` is every character (on when any has it on).
    pub fn rows(&self, who: Option<&str>) -> Vec<AddonRow> {
        self.list
            .iter()
            .map(|a| {
                let enabled = match who {
                    Some(c) => self.store.enabled_for(&a.name, a.default_state, Some(c)),
                    None if self.chars.is_empty() => a.default_state,
                    None => self.chars.iter().any(|c| self.store.enabled_for(&a.name, a.default_state, Some(c))),
                };
                AddonRow {
                    name: a.name.clone(),
                    title: a.title.clone().unwrap_or_else(|| a.name.clone()),
                    notes: a.notes.clone().unwrap_or_default(),
                    enabled,
                }
            })
            .collect()
    }

    /// Set one add-on for `who` (`None` = all characters) and write the files at once.
    pub fn set(&mut self, name: &str, who: Option<&str>, on: bool) {
        self.store.set(name, who, on);
        self.store.save();
    }
}
