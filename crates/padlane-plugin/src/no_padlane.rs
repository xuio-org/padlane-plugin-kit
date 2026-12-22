//! Stands in for `padlane.rs` when the feature "padlane" is off: nobody is there.
use crate::core::Core;
use crate::instance::{Inner, Rate};
use crate::plugin::Plugin;
use crate::track::Track;
use std::sync::Arc;

#[derive(Default)]
pub struct Padlane;

impl Padlane {
    pub fn join<P: Plugin>(&self, _inner: &Arc<Inner<P>>, _rate: Rate) {}
    pub fn leave(&self) {}
    pub fn set_rate(&self, _rate: Rate) {}
    pub fn set_track(&self, _now: Track) {}
    pub fn loaded(&self) {}
    #[cfg(feature = "window")]
    pub fn connection(&self) -> Option<crate::window::Connection> {
        None
    }
}

#[derive(Default)]
pub struct Post;

impl Post {
    pub fn send(&self, _core: &Core) {}
}
