//! Connection from a plugin to Padlane Host.
//!
//! A plugin implements `Endpoint` and joins the `Link` when its host application activates it. One link per
//! process and plugin binary carries all its instances. Without Padlane nothing happens: the link looks for the
//! socket every 2 s, and the plugin works as any other.
//!

#[allow(dead_code)]
mod anchor;
#[allow(dead_code)] // used by the connection, which comes next
mod outbox;
#[allow(dead_code)]
mod sys;

pub use anchor::{Anchor, Next, Sample};
pub use sys::now_ns;

/// The version of the protocol.
pub const PROTO: u32 = 0;
