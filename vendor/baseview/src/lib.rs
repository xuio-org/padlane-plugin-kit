//! Trimmed to macOS. What differs from upstream: PATCHES.md.
#![allow(unexpected_cfgs, deprecated, unused, mismatched_lifetime_syntaxes, static_mut_refs)]
#[cfg(target_os = "macos")]
mod macos;

mod clipboard;
mod event;
// PATCH: frame timer interval rules.
mod frame_rate;
mod keyboard;
mod mouse_cursor;
// PATCH: a window that cannot open is an error, not a panic.
mod open_error;
// PATCH: panics stay inside the system callbacks.
mod panic_guard;
mod window;
mod window_info;
mod window_open_options;

#[cfg(feature = "opengl")]
pub mod gl;

pub use clipboard::*;
pub use event::*;
// PATCH: input-to-present statistics.
pub use frame_rate::{input_latency, reset_input_latency, InputLatency};
pub use mouse_cursor::MouseCursor;
pub use open_error::OpenError;
pub use window::*;
pub use window_info::*;
pub use window_open_options::*;
