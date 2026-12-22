//! Values, manifest and state of a Padlane plugin. Knows neither VST3 nor sockets.
//!
//! * [`Manifest`] says what a plugin has: values, triggers, holds, commands, events, streams.
//! * [`Store`] is the one owner of the state. The audio thread reads and writes plain numbers in it
//!   without locks; everything else happens on the control side.
//! * [`Value`] is one value of any type, [`PluginError`] a refusal with its code.
#![forbid(unsafe_code)]

mod check;
mod error;
mod manifest;
mod store;
mod timed;
mod value;

pub use error::{Code, PluginError};
pub use manifest::{param_id, Class, Command, CommandClass, Event, Field, Manifest, Press, Range, Stream, StreamKind, Type, Unit, ValueDef};
pub use store::{Cursor, Delta, Edit, Gesture, Id, LiveEdit, Origin, State, Store};
pub use timed::{Timed, MAX_TIMED};
pub use value::{Fit, Value, Wave};

/// Largest whole number that JSON readers keep exactly.
pub const MAX_WHOLE: f64 = 9_007_199_254_740_991.0;
/// Most JSON bytes of one value.
pub const MAX_VALUE_BYTES: usize = 64 * 1024;
/// Most JSON bytes of a manifest.
pub const MAX_MANIFEST_BYTES: usize = 256 * 1024;
