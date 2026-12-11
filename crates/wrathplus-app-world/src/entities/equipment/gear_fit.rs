//! Per-body fit of worn helms and shoulders (`gear_fit.json`, next to the `WRATHPLUS_OWN_GEAR` remap; `WRATHPLUS_GEAR_FIT`
//! names another file). Our helm and pauldron models are fitted once to a stock-shaped box and hang on the body's attachment
//! point; the four bodies (Haldfolk and Aurenai, both sexes) do not share shoulder and head shapes, so each gets a default
//! correction, and a piece whose own pivot is off gets one more on top. Rows are keyed by body (`HuM HuF BeM BeF`, the helm
//! file suffix) under `helm`, `shoulderL`, `shoulderR`; inside a section `default` applies to every piece, a display id
//! to that piece (both apply, default first). A fit is `t` (yards, in the attachment bone's frame, as the offset is), `r`
//! (degrees, XYZ; or `q`, a quaternion x y z w) and `s` (uniform scale about the attachment point). tools/fit_probe.py writes the rows from wearer-relative
//! shifts; tools/fit_sheets.py renders the result.

use std::collections::HashMap;

use bevy::prelude::*;

use super::ItemModelKind;

const ENV: &str = "WRATHPLUS_GEAR_FIT";
const OWN_GEAR_ENV: &str = "WRATHPLUS_OWN_GEAR";

fn one() -> f32 {
    1.0
}

#[derive(serde::Deserialize, Clone, Copy)]
struct Fit {
    #[serde(default)]
    t: [f32; 3],
    #[serde(default)]
    r: [f32; 3],
    /// A quaternion (x, y, z, w) in the attachment frame, which wins over `r` (what tools/fit_probe.py writes).
    #[serde(default)]
    q: Option<[f32; 4]>,
    #[serde(default = "one")]
    s: f32,
}

impl Fit {
    fn transform(self) -> Transform {
        Transform {
            translation: Vec3::from(self.t),
            rotation: self.q.map_or_else(
                || {
                    Quat::from_euler(
                        EulerRot::XYZ,
                        self.r[0].to_radians(),
                        self.r[1].to_radians(),
                        self.r[2].to_radians(),
                    )
                },
                |q| Quat::from_xyzw(q[0], q[1], q[2], q[3]).normalize(),
            ),
            scale: Vec3::splat(self.s),
        }
    }
}

/// section -> (`default` | display id) -> body key -> fit.
type Section = HashMap<String, HashMap<String, Fit>>;

#[derive(serde::Deserialize, Default)]
struct File {
    #[serde(default)]
    helm: Section,
    #[serde(default, rename = "shoulderL")]
    shoulder_l: Section,
    #[serde(default, rename = "shoulderR")]
    shoulder_r: Section,
}

/// Where `gear_fit.json` is (or would be): `WRATHPLUS_GEAR_FIT`, else beside the `WRATHPLUS_OWN_GEAR` remap.
pub fn fit_path() -> Option<std::path::PathBuf> {
    std::env::var_os(ENV).map(std::path::PathBuf::from).or_else(|| {
        std::env::var_os(OWN_GEAR_ENV).map(|p| std::path::Path::new(&p).with_file_name("gear_fit.json"))
    })
}

/// Which of the three fitted pieces a root is (the live fit editor, crates/lab/src/fit_edit.rs).
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum FitSlot {
    Helm,
    ShoulderL,
    ShoulderR,
}

/// Stamped on a helm or shoulder root: what the editor needs to re-seat it by hand. `base` is the fit
/// the table gave (`offset` is the attachment point's own offset, the root's translation is `offset + base.translation`).
#[derive(Component, Clone, Copy, Debug)]
pub struct FitTag {
    pub slot: FitSlot,
    pub display: u32,
    pub body: (u8, u8),
    pub offset: Vec3,
    pub base: Transform,
}

impl FitTag {
    pub(crate) fn new(kind: ItemModelKind, display: u32, body: (u8, u8), offset: Vec3, base: Transform) -> Option<Self> {
        let slot = match kind {
            ItemModelKind::Helm { .. } => FitSlot::Helm,
            ItemModelKind::ShoulderLeft => FitSlot::ShoulderL,
            ItemModelKind::ShoulderRight => FitSlot::ShoulderR,
            _ => return None,
        };
        Some(Self { slot, display, body, offset, base })
    }
}

fn table() -> &'static File {
    static T: std::sync::OnceLock<File> = std::sync::OnceLock::new();
    T.get_or_init(|| {
        let path = fit_path();
        let Some(path) = path else {
            return File::default();
        };
        match std::fs::read(&path) {
            Ok(b) => serde_json::from_slice(&b).unwrap_or_else(|e| {
                warn!("DATA REJECTED: {}: {e}", path.display());
                File::default()
            }),
            Err(_) => File::default(),
        }
    })
}

/// The body key of a race and sex: the helm file suffix (`HuM`).
pub fn body_key(race: u8, sex: u8) -> String {
    super::helm_model("", race, sex)
        .trim_start_matches('_')
        .trim_end_matches(".m2")
        .to_owned()
}

/// The correction a helm or shoulder piece of `display` wants on this body: identity for any other slot or no file.
pub(super) fn fit_for(kind: ItemModelKind, display: u32, body: (u8, u8)) -> Transform {
    let t = table();
    let section = match kind {
        ItemModelKind::Helm { .. } => &t.helm,
        ItemModelKind::ShoulderLeft => &t.shoulder_l,
        ItemModelKind::ShoulderRight => &t.shoulder_r,
        _ => return Transform::IDENTITY,
    };
    if section.is_empty() {
        return Transform::IDENTITY;
    }
    let key = body_key(body.0, body.1);
    let pick = |row: &str| section.get(row).and_then(|r| r.get(&key)).map(|f| f.transform());
    let (d, i) = (
        pick("default").unwrap_or(Transform::IDENTITY),
        pick(&display.to_string()).unwrap_or(Transform::IDENTITY),
    );
    Transform {
        translation: d.translation + i.translation,
        rotation: d.rotation * i.rotation,
        scale: d.scale * i.scale,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn body_keys_are_the_helm_file_suffixes() {
        assert_eq!(body_key(1, 0), "HuM");
        assert_eq!(body_key(1, 1), "HuF");
        assert_eq!(body_key(10, 0), "BeM");
        assert_eq!(body_key(10, 1), "BeF");
    }

    #[test]
    fn a_fit_is_translation_rotation_and_uniform_scale() {
        let f = Fit {
            t: [0.0, 0.1, 0.0],
            r: [0.0, 90.0, 0.0],
            q: None,
            s: 1.2,
        }
        .transform();
        assert!((f.translation.y - 0.1).abs() < 1e-6);
        assert!((f.scale.x - 1.2).abs() < 1e-6);
        assert!((f.rotation.angle_between(Quat::from_rotation_y(std::f32::consts::FRAC_PI_2))).abs() < 1e-5);
    }
}
