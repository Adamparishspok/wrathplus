//! Bevy's 2D opaque pass, skipped when both its phases are empty, which on our cameras they always
//! are (UI quads are transparent, Bevy UI and egui draw in their own nodes). The first pass to
//! touch the view target clears it, so the transparent pass after it takes the clear.
//! Registered under Bevy's own label: `add_node` is a map insert, so it replaces the node and the
//! edges keyed by label carry over.

use bevy::core_pipeline::{Core2d, Core2dSystems};
use bevy::core_pipeline::core_2d::{AlphaMask2d, Opaque2d};
use bevy::ecs::query::QueryItem;
use bevy::prelude::*;
use wrathplus_world::view_pass::{view_pass, NodeRunError, ViewPass};
use bevy::render::camera::ExtractedCamera;
use bevy::render::diagnostic::RecordDiagnostics;
use bevy::render::render_phase::{TrackedRenderPass, ViewBinnedRenderPhases};
use bevy::render::render_resource::{CommandEncoderDescriptor, RenderPassDescriptor, StoreOp};
use bevy::render::renderer::RenderContext;
use bevy::render::view::{ExtractedView, ViewDepthStencilTexture, ViewTarget};
use bevy::render::RenderApp;

#[derive(Default)]
struct SkipEmptyOpaque2dNode;

impl ViewPass for SkipEmptyOpaque2dNode {
    type ViewQuery = (
        &'static ExtractedCamera,
        &'static ExtractedView,
        &'static ViewTarget,
        &'static ViewDepthStencilTexture,
    );

    fn run(
        render_context: &mut RenderContext<'_, '_>,
        view_entity: Entity,
        (camera, view, target, depth): QueryItem<'_, '_, Self::ViewQuery>,
        world: &World,
    ) -> Result<(), NodeRunError> {
        let (Some(opaque_phases), Some(alpha_mask_phases)) = (
            world.get_resource::<ViewBinnedRenderPhases<Opaque2d>>(),
            world.get_resource::<ViewBinnedRenderPhases<AlphaMask2d>>(),
        ) else {
            return Ok(());
        };
                let (Some(opaque_phase), Some(alpha_mask_phase)) = (
            opaque_phases.get(&view.retained_view_entity),
            alpha_mask_phases.get(&view.retained_view_entity),
        ) else {
            return Ok(());
        };
        // The one line Bevy's node lacks: the transparent pass that follows opens unconditionally
        // and takes the target's first-call clear.
        if opaque_phase.is_empty() && alpha_mask_phase.is_empty() {
            return Ok(());
        }

        let diagnostics = render_context.diagnostic_recorder();

        let diagnostics = diagnostics.as_deref();
        let color_attachments = [Some(target.get_color_attachment())];
        let depth_stencil_attachment = Some(depth.get_attachment(StoreOp::Store));

        let mut render_pass = render_context.begin_tracked_render_pass(RenderPassDescriptor {
            label: Some("main_opaque_pass_2d"),
            color_attachments: &color_attachments,
            depth_stencil_attachment,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        let pass_span = diagnostics.pass_span(&mut render_pass, "main_opaque_pass_2d");
        if let Some(viewport) = camera.viewport.as_ref() {
            render_pass.set_camera_viewport(viewport);
        }
        if !opaque_phase.is_empty() {
            if let Err(err) = opaque_phase.render(&mut render_pass, world, view_entity) {
                error!("Error encountered while rendering the 2d opaque phase {err:?}");
            }
        }
        if !alpha_mask_phase.is_empty() {
            if let Err(err) = alpha_mask_phase.render(&mut render_pass, world, view_entity) {
                error!("Error encountered while rendering the 2d alpha mask phase {err:?}");
            }
        }
        pass_span.end(&mut render_pass);
        Ok(())
    }
}

/// Replaces Bevy's 2D opaque node; must be added after `DefaultPlugins` registers the original
/// (by [`crate::ui_pass::PlayerUiPlugin`]).
pub struct SkipEmptyOpaque2dPlugin;

impl Plugin for SkipEmptyOpaque2dPlugin {
    fn build(&self, app: &mut App) {
        let Some(render_app) = app.get_sub_app_mut(RenderApp) else {
            return;
        };
        render_app.add_systems(
            Core2d,
            view_pass::<SkipEmptyOpaque2dNode>
                .in_set(Core2dSystems::MainPass)
                .before(wrathplus_world::ffx_glow::FfxTransparent2dSet),
        );
    }

    fn finish(&self, app: &mut App) {
        let Some(render_app) = app.get_sub_app_mut(RenderApp) else {
            return;
        };
        render_app
            .remove_systems_in_set(
                Core2d,
                bevy::core_pipeline::core_2d::main_opaque_pass_2d,
                bevy::ecs::schedule::ScheduleCleanupPolicy::RemoveSystemsOnly,
            )
            .expect("bevy's opaque 2D pass is in Core2d");
    }
}
