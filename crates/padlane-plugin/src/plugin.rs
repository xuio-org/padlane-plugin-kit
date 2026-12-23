//! What an author writes: a [`Plugin`] for the sound and, if it is needed, a [`Control`] for everything else.
use crate::core::{Block, Core, Outbox, RawEvent, MAX_FIELDS};
use crate::handles::{Event, Hold, Plain, Setup, Trigger};
use crate::transport::Transport;
use padlane_model::{Code, Manifest, PluginError, Value};
use std::cell::RefCell;

/// The sound of a plugin. Everything here except `manifest`, `new` and `rebuild` runs on the audio thread:
/// no files, no locks, no new memory. A debug build stops with a message if `process` asks for memory.
pub trait Plugin: Send + Sized + 'static {
    /// The other half, for commands and changes. `()` if there is nothing to do.
    type Control: Control;

    /// Name, values, triggers, commands. Has to be the same every time.
    fn manifest() -> Manifest;

    /// Builds both halves. Runs when Live switches the plugin on for the first time, so memory and tables are
    /// made here. Never runs while Live only looks for plugins.
    fn new(setup: &Setup) -> (Self, Self::Control);

    /// The sample rate changed. Without your own version everything is built new and recordings are lost.
    fn rebuild(old: Self, old_control: Self::Control, setup: &Setup) -> (Self, Self::Control) {
        drop((old, old_control));
        Self::new(setup)
    }

    /// Makes the next piece of sound, at most `setup.max_block` samples. `audio` holds the input and takes the output.
    fn process(&mut self, audio: &mut Audio, ctx: &mut Context);

    /// By how many samples the sound comes out late. Live evens it out. Almost always 0.
    fn latency(sample_rate: f64) -> u32 {
        let _ = sample_rate;
        0
    }

    /// The window that Live opens for the plugin. Without your own version it shows the name and the connection to
    /// Padlane. Runs each time Live asks for a window, maybe before `new`. See [`window`](crate::window).
    #[cfg(feature = "window")]
    fn window(setup: &Setup) -> crate::window::Window {
        let _ = setup;
        crate::window::Window::standard()
    }
}

/// Everything beside the sound. Never runs on the audio thread, and one call comes after the other, but not always
/// on the same thread.
pub trait Control: Send + 'static {
    /// A command of the manifest. The arguments are already checked.
    fn command(&mut self, name: &str, args: &Value) -> Result<Value, PluginError> {
        let _ = args;
        Err(PluginError::new(Code::UnknownName, format!("The command {name} isn't built yet.")))
    }

    /// Somebody changed this value in Padlane or in Live, or a saved state was loaded. Several changes in a
    /// short time come as one call. The plugin's own changes don't come here.
    fn changed(&mut self, name: &str) {
        let _ = name;
    }
}

impl Control for () {}

/// A piece of stereo sound. An effect finds the input in `left` and `right`, an instrument finds silence.
pub struct Audio<'a> {
    pub left: &'a mut [f32],
    pub right: &'a mut [f32],
    pub(crate) dry: [&'a [f32]; 2],
}

impl<'a> Audio<'a> {
    /// How many samples this piece has.
    pub fn frames(&self) -> usize {
        self.left.len()
    }

    /// The untouched input, left and right, also after `left` and `right` were changed.
    pub fn dry(&self) -> (&'a [f32], &'a [f32]) {
        (self.dry[0], self.dry[1])
    }
}

/// A MIDI note that begins or ends.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Note {
    pub sample: usize,
    pub on: bool,
    /// 60 is the C in the middle.
    pub pitch: u8,
    /// 0 to 1.
    pub velocity: f32,
    /// 0 to 15.
    pub channel: u8,
}

/// A hold that was pressed or let go.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Edge {
    pub sample: usize,
    pub on: bool,
}

/// What happens during a piece of sound. Every `sample` counts from the start of the piece.
pub struct Context<'a> {
    pub transport: &'a Transport,
    pub sample_rate: f64,
    /// Live is exporting or freezing: there is time, and nobody plays.
    pub offline: bool,
    pub(crate) core: &'a Core,
    pub(crate) block: &'a Block,
    pub(crate) out: &'a RefCell<Outbox>,
    /// Where this piece begins in the block of the host.
    pub(crate) from: usize,
    pub(crate) len: usize,
}

impl<'a> Context<'a> {
    /// The samples at which this trigger was pressed, in order, each press exactly once. A press that Padlane sent for a
    /// beat is on the sample of that beat.
    pub fn presses(&self, trigger: &Trigger) -> impl Iterator<Item = usize> + 'a {
        let id = trigger.id;
        self.edges_of(id).map(|e| e.sample)
    }

    /// Every press and release of a hold, in order, also those that Padlane sent for a beat. A tap that was shorter than a block shows as both at sample 0.
    pub fn edges(&self, hold: &Hold) -> impl Iterator<Item = Edge> + 'a {
        self.edges_of(hold.id)
    }

    fn edges_of(&self, id: padlane_model::Id) -> impl Iterator<Item = Edge> + 'a {
        let (from, to) = (self.from, self.from + self.len);
        let here = self.block.presses.iter().filter(move |p| p.id == id && (from..to).contains(&p.sample));
        here.map(move |p| Edge { sample: p.sample - from, on: p.on })
    }

    /// The exact value at a sample while automation moves it, or when Padlane sent it for a beat. `get()` of the handle is the newest value.
    pub fn at(&self, value: &impl Plain, sample: usize) -> f64 {
        self.block.at(self.core, value.id(), value.param(), self.from + sample)
    }

    /// Changes a number, switch (0 or 1) or choice (its index) from the audio thread, and tells Live.
    pub fn set(&self, value: &impl Plain, v: f64) {
        self.core.store.set(value.id(), v);
        if let Some(param) = value.param() {
            self.out.borrow_mut().param(param, self.from, self.core.store.to_normal(value.id(), self.core.store.get(value.id())));
        }
    }

    /// Sends an event. `fields` are numbers in the order of the manifest: a bool as 0 or 1, a choice as its
    /// index. Events with text are sent by the control half.
    pub fn emit(&self, event: &Event, fields: &[f64]) {
        let mut raw = RawEvent { event: event.index, len: fields.len().min(MAX_FIELDS), fields: [0.0; MAX_FIELDS] };
        raw.fields[..raw.len].copy_from_slice(&fields[..raw.len]);
        self.out.borrow_mut().event(self.core, raw);
    }

    /// The MIDI notes of an instrument, in order.
    pub fn notes(&self) -> impl Iterator<Item = Note> + 'a {
        let (from, to) = (self.from, self.from + self.len);
        self.block.notes.iter().filter(move |n| (from..to).contains(&n.sample)).map(move |n| Note { sample: n.sample - from, ..*n })
    }

    /// When a sample leaves the plugin, on the clock that anchors use.
    pub fn at_ns(&self, sample: usize) -> u64 {
        self.block.clock.at_ns(self.from + sample)
    }
}
