//! VST3 plugins in Rust: shell, parameters, state, bar clock.

pub mod bins;
pub mod clock;
pub mod core;
pub mod guard;
pub mod handles;
mod instance;
#[cfg(feature = "padlane")]
mod padlane;
#[cfg(not(feature = "padlane"))]
#[path = "no_padlane.rs"]
mod padlane;
mod plugin;
pub mod ring;
pub mod shared;
mod text;
pub mod track;
pub mod transport;
#[cfg(feature = "window")]
#[allow(non_snake_case)]
mod view;
#[allow(non_snake_case, clippy::missing_safety_doc, clippy::unnecessary_cast)]
pub mod vst;
#[cfg(feature = "window")]
pub mod window;
pub mod worker;

pub use crate::bins::{Bins, Scope, ScopeLook, Spectrum, SpectrumLook};
pub use crate::core::{Moving, Next};
pub use handles::{Anchor, Choice, Data, Event, Hold, Level, Number, Plain, Reason, Setup, Switch, Trigger};
pub use padlane_model as model;
pub use plugin::{Audio, Context, Control, Edge, Note, Plugin};
pub use transport::{Change, Grid, Transport};

#[cfg(all(test, debug_assertions))]
#[global_allocator]
static ALLOC: guard::AudioAlloc = guard::AudioAlloc;

/// The example in the template's guide has to compile.
#[cfg(doctest)]
#[doc = include_str!("../../../templates/plugin/AGENTS.md")]
struct Guide;

// The tests also compile the demo plugin, which knows this crate by its name.
#[cfg(test)]
extern crate self as padlane_plugin;
#[cfg(test)]
mod tests;
