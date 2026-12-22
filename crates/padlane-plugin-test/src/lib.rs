//! Runs a VST3 plugin without a DAW and checks what it plays.
//!
//! The same code is behind the command line tool `plugin-test` and behind a plugin's own tests:
//!
//! ```no_run
//! use padlane_plugin_test::{null_test, Audio, Host, Render, Signal};
//!
//! let host = Host::load("target/bundle/My Plugin.vst3").unwrap();
//! let input = Audio::signal(Signal::Noise, 48000.0, 48000);
//! let a = host.render(&Render { block: 64, ..Render::default() }, Some(&input)).unwrap();
//! let b = host.render(&Render { block: 512, ..Render::default() }, Some(&input)).unwrap();
//! assert!(null_test(&a.audio, &b.audio, 0.0).passed());
//! ```
//!
//! | Module | Content |
//! |---|---|
//! | [`Host`], [`Instance`] | load a bundle, make instances, process blocks |
//! | [`Render`], [`Script`] | WAV in, WAV out, with a timeline of what the DAW and the player do |
//! | [`null_test`], [`onsets`] | compare results |
//! | [`endurance`] | many instances in real time |
//! | [`run()`] | keep a plugin running, to talk to it through the link |
//! | [`stage`] | everything a plugin must survive before it goes on a stage |
//!
//! Only macOS for now: that is where bundles are loaded through CoreFoundation.
//!
//! A plugin built with the link would connect to a running Padlane Host. Call [`stay_alone`] first in a test
//! (the tool does it by itself).

#![allow(unexpected_cfgs)] // from the macros of `objc`

mod audio;
mod beats;
mod com;
pub mod endurance;
mod host;
mod render;
mod run;
mod script;
pub mod stage;
mod system;
pub mod window;

pub use audio::{compare_onsets, null_test, onsets, Audio, Difference, Null, Random, Signal};
pub use com::Edit;
pub use host::{Block, ClassInfo, Host, Instance, Note, Param, Setup, State, INFINITE_TAIL};
pub use render::{Compared, Render, Rendered};
pub use run::{run, Run};
pub use script::{Action, Script, Step, Transport};
pub use system::{run_main_queue, stay_alone};

/// A sentence that says what went wrong.
#[derive(Debug, Clone, PartialEq)]
pub struct Error(pub String);

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Error {}

/// The result of everything here that can fail.
pub type Result<T> = std::result::Result<T, Error>;

pub(crate) fn err(text: impl Into<String>) -> Error {
    Error(text.into())
}
