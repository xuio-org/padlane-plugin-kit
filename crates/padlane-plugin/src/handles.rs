//! Handles to the things in the manifest. [`Setup`] makes them by name; they are cheap to clone and work in
//! both halves of a plugin.
use crate::bins::{self, Bins, Scope, ScopeLook, Spectrum, SpectrumLook};
use crate::core::{Core, Moving};
use crate::shared::{shared, Shared};
use padlane_model::{Id, PluginError, StreamKind, Type, Value};
use std::sync::Arc;

/// Why the plugin is being built.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reason {
    First,
    SampleRate,
    /// `process` panicked. The values are as they were.
    AfterPanic,
}

/// What `new` gets: how the sound will run, and the handles.
///
/// Asking for a name that isn't in the manifest, or as the wrong type, panics with a message that says so. The
/// plugin then lets the sound through unchanged, and the message is in the log.
pub struct Setup {
    pub sample_rate: f64,
    /// `process` never gets more samples than this at once.
    pub max_block: usize,
    pub offline: bool,
    pub reason: Reason,
    pub(crate) core: Arc<Core>,
}

macro_rules! handle {
    ($(#[$doc:meta])* $name:ident) => {
        $(#[$doc])*
        #[derive(Clone)]
        pub struct $name {
            pub(crate) core: Arc<Core>,
            pub(crate) id: Id,
            /// Not every kind of handle asks for it.
            #[allow(dead_code)]
            pub(crate) param: Option<usize>,
        }
    };
}
handle!(/// A `number` or `int`.
    Number);
handle!(/// A `bool`.
    Switch);
handle!(/// A `choice`.
    Choice);
handle!(/// Acts once per press. See [`Context::presses`](crate::Context::presses).
    Trigger);
handle!(/// On as long as somebody holds it. See [`Context::edges`](crate::Context::edges).
    Hold);
handle!(/// A text, colour, list, object or wave. For the control half; the sound reads it through [`Data::reader`].
    Data);

/// A handle whose value is one number: [`Number`], [`Switch`] and [`Choice`].
pub trait Plain {
    #[doc(hidden)]
    fn id(&self) -> Id;
    #[doc(hidden)]
    fn param(&self) -> Option<usize>;
}
macro_rules! plain {
    ($($name:ident)*) => {$(impl Plain for $name {
        fn id(&self) -> Id { self.id }
        fn param(&self) -> Option<usize> { self.param }
    })*};
}
plain!(Number Switch Choice);

impl Number {
    /// The newest value.
    pub fn get(&self) -> f64 {
        self.core.store.get(self.id)
    }
    /// Changes it from the control half. In `process` use [`Context::set`](crate::Context::set).
    pub fn set(&self, v: f64) {
        let whole = matches!(self.core.value_type(self.id), Some(Type::Int(_)));
        self.core.put(self.id, if whole { Value::Int(v.round() as i64) } else { Value::Number(v) });
    }
}

impl Switch {
    /// Is it on?
    pub fn is_on(&self) -> bool {
        self.core.store.is_on(self.id)
    }
    /// Changes it from the control half. In `process` use [`Context::set`](crate::Context::set).
    pub fn set(&self, on: bool) {
        self.core.put(self.id, Value::Bool(on));
    }
}

impl Choice {
    /// Which option, counted from 0.
    pub fn index(&self) -> usize {
        self.core.store.get(self.id) as usize
    }
    /// Changes it from the control half. In `process` use [`Context::set`](crate::Context::set).
    pub fn set(&self, index: usize) {
        if let Some(Type::Choice { options }) = self.core.value_type(self.id) {
            self.core.put(self.id, Value::Text(options[index.min(options.len() - 1)].clone()));
        }
    }
}

impl Trigger {
    /// Presses it, as if somebody had. The sound sees it in the next block.
    pub fn press(&self) {
        self.core.store.trigger(self.id);
    }
}

impl Hold {
    /// Does anybody hold it right now?
    pub fn is_on(&self) -> bool {
        self.core.store.is_on(self.id)
    }
}

impl Data {
    pub fn get(&self) -> Value {
        self.core.store.value(self.id)
    }
    /// Replaces the value.
    pub fn put(&self, v: impl Into<Value>) -> Result<(), PluginError> {
        self.core.store.put(self.id, v).map(drop)
    }
    /// Changes the value in one step: nobody else can change it in between.
    pub fn update(&self, change: impl FnOnce(&mut Value)) -> Result<(), PluginError> {
        self.core.store.update(self.id, change).map(drop)
    }
    /// The way into `process`: `convert` turns the value into whatever the sound needs, now and after every
    /// change, beside the audio thread. The sound gets the finished result, whole and without waiting.
    pub fn reader<T: Send + 'static>(&self, convert: impl Fn(&Value) -> T + Send + 'static) -> Shared<T> {
        self.core.follow(self.id, |v| {
            let (publisher, reader) = shared(convert(v));
            (reader, Box::new(move |v: &Value| {
                publisher.publish(convert(v));
                publisher.is_read()
            }))
        })
    }
}

/// A stream that shows a number, such as a level. The newest one counts.
#[derive(Clone)]
pub struct Level {
    core: Arc<Core>,
    index: usize,
}

impl Level {
    /// From any thread, also in `process`.
    pub fn set(&self, v: f64) {
        self.core.streams[self.index].level(v);
    }
}

/// A stream that shows something moving, such as a playhead. The page draws the movement itself.
#[derive(Clone)]
pub struct Anchor {
    core: Arc<Core>,
    index: usize,
}

impl Anchor {
    /// Says where it is and how fast it moves. From `process`, as often as you like: only what is new is sent.
    pub fn set(&self, moving: &Moving) {
        self.core.streams[self.index].anchor(moving);
    }
}

/// An event of the manifest.
#[derive(Clone)]
pub struct Event {
    core: Arc<Core>,
    pub(crate) index: usize,
}

impl Event {
    /// Sends it from the control half, with any fields. In `process` use [`Context::emit`](crate::Context::emit).
    pub fn send(&self, data: Value) {
        self.core.send_event(self.index, data);
    }
}

impl Setup {
    fn value(&self, name: &str, what: &str, fits: impl Fn(&Type) -> bool) -> (Arc<Core>, Id, Option<usize>) {
        let store = &self.core.store;
        let found = store.id(name).filter(|id| self.core.value_type(*id).is_some_and(fits));
        let Some(id) = found else { self.missing(name, what) };
        (self.core.clone(), id, self.core.param_of(id))
    }

    fn missing(&self, name: &str, what: &str) -> ! {
        panic!("The manifest of {} has no {what} with the name {name:?}.", self.core.store.manifest().kind)
    }

    pub fn number(&self, name: &str) -> Number {
        let (core, id, param) = self.value(name, "number or int", |t| matches!(t, Type::Number(_) | Type::Int(_)));
        Number { core, id, param }
    }
    pub fn switch(&self, name: &str) -> Switch {
        let (core, id, param) = self.value(name, "bool", |t| matches!(t, Type::Bool));
        Switch { core, id, param }
    }
    pub fn choice(&self, name: &str) -> Choice {
        let (core, id, param) = self.value(name, "choice", |t| matches!(t, Type::Choice { .. }));
        Choice { core, id, param }
    }
    pub fn data(&self, name: &str) -> Data {
        let big = |t: &Type| !matches!(t, Type::Number(_) | Type::Int(_) | Type::Bool | Type::Choice { .. });
        let (core, id, param) = self.value(name, "text, colour, list, object or wave", big);
        Data { core, id, param }
    }
    pub fn trigger(&self, name: &str) -> Trigger {
        let id = self.core.store.id(name).filter(|id| self.core.store.is_trigger(*id));
        let id = id.unwrap_or_else(|| self.missing(name, "trigger"));
        Trigger { core: self.core.clone(), id, param: self.core.param_of(id) }
    }
    pub fn hold(&self, name: &str) -> Hold {
        let id = self.core.store.id(name).filter(|id| self.core.store.is_hold(*id));
        let id = id.unwrap_or_else(|| self.missing(name, "hold"));
        Hold { core: self.core.clone(), id, param: self.core.param_of(id) }
    }
    fn stream(&self, name: &str, what: &str, fits: impl Fn(&StreamKind) -> bool) -> usize {
        let streams = &self.core.store.manifest().streams;
        let found = streams.iter().position(|(n, s)| n == name && fits(&s.kind));
        found.unwrap_or_else(|| self.missing(name, what))
    }
    pub fn level(&self, name: &str) -> Level {
        Level { core: self.core.clone(), index: self.stream(name, "number stream", |k| matches!(k, StreamKind::Value(_))) }
    }
    pub fn anchor(&self, name: &str) -> Anchor {
        Anchor { core: self.core.clone(), index: self.stream(name, "anchor stream", |k| matches!(k, StreamKind::Anchor { .. })) }
    }
    /// A stream of the type `bins`: to set its points yourself, or to show it in the window.
    pub fn bins(&self, name: &str) -> Bins {
        Bins { core: self.core.clone(), index: self.stream(name, "bins stream", |k| matches!(k, StreamKind::Bins { .. })) }
    }
    /// Makes a stream of the type `bins` a live spectrum of what [`Spectrum::feed`] gets. For `Plugin::new`.
    pub fn spectrum(&self, name: &str, look: &SpectrumLook) -> Spectrum {
        bins::spectrum(self.bins(name), self.sample_rate, self.max_block, look)
    }
    /// Makes a stream of the type `bins` an oscilloscope of what [`Scope::feed`] gets. For `Plugin::new`.
    pub fn scope(&self, name: &str, look: &ScopeLook) -> Scope {
        bins::scope(self.bins(name), self.sample_rate, self.max_block, look)
    }
    pub fn event(&self, name: &str) -> Event {
        let index = self.core.store.manifest().events.iter().position(|(n, _)| n == name);
        Event { core: self.core.clone(), index: index.unwrap_or_else(|| self.missing(name, "event")) }
    }
}
