//! Bevy 0.20 made `bevy::ui::widget::Button` a deprecated alias of a crate-private type, so it can
//! no longer be named or spawned outside Bevy. The native glue screens keep their
//! `Interaction`-driven buttons through this marker, which requires what Bevy's did. Moving them to
//! `bevy::ui_widgets::Button` with `Hovered`/`Pressed` is the follow-up, before Bevy drops
//! `Interaction`.
#![allow(deprecated)]

use bevy::prelude::*;

/// Marker for a clickable glue button: a node that blocks focus and carries an `Interaction`.
#[derive(Component, Debug, Default, Clone, Copy, PartialEq, Eq)]
#[require(Node, bevy::ui::FocusPolicy::Block, bevy::ui::Interaction)]
pub struct Button;
