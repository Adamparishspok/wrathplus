//! `WRATHPLUS_CUSTOM_GLTF_AURA_MODELS=<spell>=<file>[@<scale>][:<x>,<y>,<z>[,<yaw degrees>]],...` hangs a glTF on every unit
//! that carries the aura, for as long as it does: the battleground flag-carrier auras (23333, 23335) show our own First
//! Banner and Second Banner standards on the carrier's back instead of the stock flag model. The offset is from the unit's
//! root in yards (bevy axes, +Z front); a glTF is authored facing +Z, so the default yaw 180 turns it to face behind.

use bevy::gltf::GltfAssetLabel;
use bevy::prelude::*;

pub(super) const AURA_MODELS_ENV: &str = "WRATHPLUS_CUSTOM_GLTF_AURA_MODELS";

/// One entry as (spell, file, scale, offset, yaw degrees).
fn parse_entry(entry: &str) -> Option<(u32, String, f32, Vec3, f32)> {
    let (id, rest) = entry.split_once('=')?;
    let (rest, place) = match rest.split_once(':') {
        Some((r, p)) => (r, Some(p)),
        None => (rest, None),
    };
    let (file, k) = match rest.trim().split_once('@') {
        Some((f, k)) => (f, k.trim().parse().ok()?),
        None => (rest.trim(), 1.0),
    };
    let mut offset = Vec3::new(0.0, 0.9, -0.35);
    let mut yaw = 180.0;
    if let Some(p) = place {
        let v: Vec<f32> = p.split(',').filter_map(|n| n.trim().parse().ok()).collect();
        if v.len() >= 3 {
            offset = Vec3::new(v[0], v[1], v[2]);
        }
        if let Some(y) = v.get(3) {
            yaw = *y;
        }
    }
    Some((id.trim().parse().ok()?, file.trim().to_string(), k, offset, yaw))
}

/// The glTF child of a unit for one aura.
#[derive(Component)]
pub(super) struct AuraModel(u32);

pub(super) fn tend_aura_models(
    mut commands: Commands,
    assets: Res<AssetServer>,
    packets: Option<Res<crate::net::wrath_auras::PacketAuras>>,
    units: Query<(Entity, &crate::net::Guid, Option<&Children>)>,
    models: Query<&AuraModel>,
    mut table: Local<Option<Vec<(u32, String, f32, Vec3, f32)>>>,
) {
    let Some(packets) = packets else {
        return;
    };
    let table = table.get_or_insert_with(|| {
        std::env::var(AURA_MODELS_ENV)
            .map(|l| l.split(',').filter_map(parse_entry).collect())
            .unwrap_or_default()
    });
    for (unit, guid, children) in &units {
        let held: Vec<u32> = packets
            .by_guid
            .get(&guid.0)
            .map(|s| s.iter().map(|a| a.aura.spell_id).collect())
            .unwrap_or_default();
        let mut have = Vec::new();
        for c in children.into_iter().flat_map(|c| c.iter()) {
            if let Ok(AuraModel(spell)) = models.get(c) {
                if held.contains(spell) {
                    have.push(*spell);
                } else {
                    commands.entity(c).despawn();
                }
            }
        }
        for (spell, file, k, offset, yaw) in table.iter() {
            if !held.contains(spell) || have.contains(spell) {
                continue;
            }
            info!("custom_gltf: aura {spell} on {unit:?}: {file}");
            commands.spawn((
                super::CustomModel,
                AuraModel(*spell),
                WorldAssetRoot(assets.load(GltfAssetLabel::Scene(0).from_asset(format!("custom://{file}")))),
                Transform::from_translation(*offset)
                    .with_rotation(Quat::from_rotation_y(yaw.to_radians()))
                    .with_scale(Vec3::splat(*k)),
                ChildOf(unit),
            ))
            .observe(super::make_unlit);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::parse_entry;

    #[test]
    fn entries_carry_scale_offset_and_yaw() {
        let (id, f, k, o, yaw) = parse_entry("23333=gen/world/flag_second.glb@0.6:0,1,-0.4,90").unwrap();
        assert_eq!((id, f.as_str(), k, yaw), (23333, "gen/world/flag_second.glb", 0.6, 90.0));
        assert_eq!((o.x, o.y, o.z), (0.0, 1.0, -0.4));
        let (_, _, k, o, yaw) = parse_entry("23335=gen/x.glb").unwrap();
        assert_eq!((k, o.y, yaw), (1.0, 0.9, 180.0));
    }
}
