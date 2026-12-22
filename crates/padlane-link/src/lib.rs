//! Connection from a plugin to Padlane Host.
//!
//! A plugin implements [`Endpoint`] and joins the [`Link`] when its host application activates it. One link per
//! process and plugin binary carries all its instances. Without Padlane nothing happens: the link looks for the
//! socket every 2 s, and the plugin works as any other.
//!
//! [`transcript`] replays the conversations of the contract against a plugin, for tests.
//!
//! Known limit: triggers and holds that somebody presses on a tablet are not recorded by Live. Values are.

mod anchor;
mod core;
mod lines;
mod link;
mod outbox;
mod sys;
pub mod transcript;

pub use anchor::{Anchor, Next, Sample};
pub use link::{Endpoint, Instance, Level, Link, Sender, Status, Track};
pub use sys::now_ns;

/// The version of the protocol.
pub const PROTO: u32 = 0;
