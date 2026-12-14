//! Bevy 0.19 runs render passes as systems in the camera schedules (`Core3d`, `Core2d`) instead
//! of render-graph nodes. [`ViewPass`] keeps a pass's body in the shape a `ViewNode` had (one
//! view's query item, the render world, the context) and [`view_pass`] is the system that runs it,
//! skipped for a view the query does not match, as `ViewNodeRunner` skipped it.

use bevy::ecs::query::{QueryItem, ReadOnlyQueryData};
use bevy::prelude::*;
use bevy::render::renderer::{RenderContext, ViewQuery};

/// A pass's error: logged once per frame it happens, the frame goes on.
pub type NodeRunError = Box<dyn std::error::Error + Send + Sync>;

pub trait ViewPass: Send + Sync + 'static {
    type ViewQuery: ReadOnlyQueryData + 'static;
    fn run(
        render_context: &mut RenderContext<'_, '_>,
        view_entity: Entity,
        item: QueryItem<'_, '_, Self::ViewQuery>,
        world: &World,
    ) -> Result<(), NodeRunError>;
}

/// The system for pass `P`: add it to `Core3d`/`Core2d` with the ordering its graph edges had.
pub fn view_pass<P: ViewPass>(world: &World, view: ViewQuery<P::ViewQuery>, mut ctx: RenderContext) {
    let entity = view.entity();
    if let Err(e) = P::run(&mut ctx, entity, view.into_inner(), world) {
        error!("{}: {e}", std::any::type_name::<P>());
    }
}
