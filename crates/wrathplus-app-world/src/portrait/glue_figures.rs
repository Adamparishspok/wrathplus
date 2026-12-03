//! Select-screen characters stood straight in a caller's own 3D scene, any number at once: the
//! glue booth draws one character into one image, so a scene that shows a whole roster (the lab
//! camp) puts a [`GlueFigure`] on an entity per row instead. The entity is the model root; its
//! children become the M2 body the glue preview would build ([`crate::entities`] assembles it the
//! same way), lit by the body panes' fixed light and looping Stand.

use bevy::camera::visibility::RenderLayers;
use bevy::prelude::*;

use crate::entities::Creatures;
use wrathplus_assets::materials::WowModelMaterial;

use super::light::BoothLight;
use super::{
    spawn_booth_effects, spawn_booth_model, BoothBillboardSpec, BoothEffects, BoothInstance,
    BoothMotion, BoothPart, BoothRider, BoothTwins, PreviewBillboard, PreviewEffects, PreviewPart,
    PreviewRider, SelectLook,
};

/// Set by a caller whose scene is the live world (the lab camp standing in the zone): its figures keep the world's own
/// materials, so they take the live time of day, weather and the world's point lights (a campfire, lanterns), instead of
/// the booth pane's frozen light.
#[derive(Resource, Default, Clone, Copy)]
pub struct GlueFiguresWorldLit(pub bool);

/// One roster row to stand in the caller's scene. Its [`RenderLayers`], if any, go on every part.
/// shortcut: built once per entity, so a changed look needs a fresh entity; fine while the only
/// caller respawns its rows when the roster changes.
#[derive(Component, Clone, Copy, PartialEq)]
#[require(Transform, Visibility)]
pub struct GlueFigure(pub SelectLook);

/// The assembled figure, waiting for [`stand_glue_figures`] to spawn it.
#[derive(Component)]
pub(crate) struct GlueFigureBake {
    pub(crate) display_id: u32,
    pub(crate) parts: Vec<PreviewPart>,
    pub(crate) riders: Vec<PreviewRider>,
    pub(crate) effects: Vec<PreviewEffects>,
    pub(crate) billboards: Vec<PreviewBillboard>,
    pub(crate) grip: [bool; 2],
}

/// A figure whose parts stand.
#[derive(Component)]
pub(crate) struct GlueFigureStood;

/// Spawn each assembled figure under its own entity, as the dressing room spawns its bake.
pub(super) fn stand_glue_figures(
    mut commands: Commands,
    figures: Query<(Entity, &GlueFigureBake, Option<&RenderLayers>)>,
    mut booth_light: ResMut<BoothLight>,
    mut materials: ResMut<Assets<WowModelMaterial>>,
    world_lit: Option<Res<GlueFiguresWorldLit>>,
    creatures: Option<Res<Creatures>>,
    anim_data: Option<Res<crate::creature_anim::AnimData>>,
    mut palettes: ResMut<wrathplus_world::rig_palette::RigPalettes>,
) {
    let Some(creatures) = creatures.as_deref() else {
        return;
    };
    for (root, bake, layer) in &figures {
        let Some(rig) = creatures.display_rig(bake.display_id) else {
            continue;
        };
        let world_lit = world_lit.as_ref().is_some_and(|w| w.0);
        let mut relight = |m: &Handle<WowModelMaterial>| {
            if world_lit {
                m.clone()
            } else {
                booth_light.pane.variant(m, &mut materials)
            }
        };
        let parts: Vec<BoothPart> = bake
            .parts
            .iter()
            .map(|p| BoothPart {
                skinned: p.skinned_mesh.clone(),
                static_mesh: p.static_mesh.clone(),
                material: relight(&p.material),
                alpha_anim: None,
                twins: BoothTwins::default(),
                mat_anim: false,
            })
            .collect();
        let riders: Vec<BoothRider> = bake
            .riders
            .iter()
            .map(|r| BoothRider {
                mesh: r.mesh.clone(),
                material: relight(&r.material),
                bone: r.bone,
                offset: r.offset,
                twins: BoothTwins::default(),
            })
            .collect();
        let billboards: Vec<BoothBillboardSpec> = bake
            .billboards
            .iter()
            .map(|b| BoothBillboardSpec {
                mesh: b.mesh.clone(),
                material: relight(&b.material),
                bone: b.bone,
                offset: b.offset,
                kind: b.kind,
                twins: BoothTwins::default(),
            })
            .collect();
        // Never latch a world-lane material ([`super::light`]): retry next frame.
        if booth_light.pane.take_unready() {
            continue;
        }
        let layer = layer.cloned().unwrap_or_default();
        let mut booth_rig = spawn_booth_model(
            &mut commands,
            &mut palettes,
            root,
            layer.clone(),
            &parts,
            &riders,
            rig.inverse_bindposes
                .as_ref()
                .map(|ibp| (rig.skeleton, ibp, rig.animations)),
            anim_data.as_deref().map(|a| &a.0),
            BoothMotion::Loop,
            bake.grip,
            &billboards,
            BoothInstance::default(),
        );
        let effects: Vec<BoothEffects> = bake
            .effects
            .iter()
            .map(|fx| BoothEffects {
                bone: fx.bone,
                offset: fx.offset,
                emitters: fx.emitters.clone(),
            })
            .collect();
        spawn_booth_effects(
            &mut commands,
            &mut booth_rig,
            &layer,
            booth_light.pane.buffer.as_ref(),
            &effects,
            BoothInstance::default(),
        );
        booth_rig.finish(&mut commands);
        commands
            .entity(root)
            .remove::<GlueFigureBake>()
            .insert(GlueFigureStood);
    }
}
