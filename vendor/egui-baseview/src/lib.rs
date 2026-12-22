//! What differs from upstream: PATCHES.md.
#![allow(unexpected_cfgs, deprecated, unused, mismatched_lifetime_syntaxes)]
mod renderer;
// PATCH: a panic stops the editor, not the process.
mod stop;
mod translate;
mod window;

pub use window::{
    apply_drag_event, apply_focus, mark_unchanged, merge_textures_delta, next_repaint_after,
    paint_due, set_app_hooks, AppHooks, EguiWindow, Queue,
};

pub use egui;
pub use renderer::GraphicsConfig;
