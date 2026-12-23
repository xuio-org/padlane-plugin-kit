//! The plugin's side of the connection to Padlane. Live's main thread joins and leaves, the control thread sends
//! events and messages, and the connection's own threads ask [`Inner`]. The audio thread has nothing to do with it.
use crate::core::{lock, Core, Moving, MAX_FIELDS};
use crate::instance::{Inner, Rate};
use crate::plugin::Plugin;
use crate::track::Track;
#[cfg(feature = "window")]
use crate::window::Connection;
use padlane_link::{Anchor, Endpoint, Instance, Level, Link, Next, Sample, Sender};
use padlane_model::{Field, PluginError, Store, StreamKind, Type, Value};
use std::sync::{Arc, Mutex};

/// The place of one instance on the connection.
pub struct Padlane {
    /// `None` only in tests that are about something else.
    pub link: Option<Link>,
    joined: Mutex<Option<Instance>>,
}

impl Default for Padlane {
    fn default() -> Self {
        let link = if cfg!(test) { None } else { Some(Link::shared().clone()) };
        Padlane { link, joined: Mutex::default() }
    }
}

impl Padlane {
    pub fn join<P: Plugin>(&self, inner: &Arc<Inner<P>>, rate: Rate) {
        let mut joined = lock(&self.joined);
        let (Some(link), None) = (&self.link, &*joined) else { return };
        match link.join(inner.clone(), track(inner.core.track()), rate.sample_rate, rate.max_block as u32) {
            Ok(instance) => {
                instance.set_offline(rate.offline);
                *joined = Some(instance);
            }
            Err(e) => inner.core.log(true, format!("There is no connection to Padlane: {e}")),
        }
    }

    /// Waits for a command that is still running, if this is the last instance.
    pub fn leave(&self) {
        let instance = lock(&self.joined).take();
        drop(instance);
    }

    fn tell(&self, f: impl FnOnce(&Instance)) {
        if let Some(instance) = &*lock(&self.joined) {
            f(instance);
        }
    }

    pub fn set_rate(&self, rate: Rate) {
        self.tell(|i| {
            i.set_audio(rate.sample_rate, rate.max_block as u32);
            i.set_offline(rate.offline);
        });
    }

    pub fn set_track(&self, now: Track) {
        self.tell(|i| i.set_track(track(now)));
    }

    /// What the window shows about the connection.
    #[cfg(feature = "window")]
    pub fn connection(&self) -> Option<Connection> {
        use padlane_link::Status;
        Some(match lock(&self.joined).as_ref().map(Instance::status) {
            None => Connection { good: false, what: "Not switched on", why: String::new() },
            Some(Status::Off) => Connection { good: false, what: "Padlane isn't running", why: String::new() },
            Some(Status::Waiting(why)) => Connection { good: false, what: "Waiting for approval in Padlane Host", why },
            Some(Status::Active) => Connection { good: true, what: "Connected to Padlane", why: String::new() },
            Some(Status::Refused(why)) => Connection { good: false, what: "Padlane doesn't accept this plugin", why },
        })
    }

    /// A state was loaded.
    pub fn loaded(&self) {
        self.tell(Instance::loaded);
    }
}

fn track(t: Track) -> Option<padlane_link::Track> {
    (t != Track::default()).then_some(padlane_link::Track { name: t.name, index: t.index, colour: t.colour })
}

/// Where events and messages go.
#[derive(Default)]
pub struct Post(Mutex<Option<Sender>>);

impl Post {
    /// From the control thread.
    pub fn send(&self, core: &Core) {
        let Some(sender) = &*lock(&self.0) else { return };
        for e in core.take_events() {
            if let Err(why) = sender.event(&e.name, e.data) {
                core.log(true, format!("The event {} wasn't sent: {why}", e.name));
            }
        }
        for line in core.take_log() {
            sender.log(if line.error { Level::Error } else { Level::Info }, line.msg);
        }
    }
}

impl<P: Plugin> Endpoint for Inner<P> {
    fn store(&self) -> &Arc<Store> {
        &self.core.store
    }

    fn command(&self, name: &str, args: &Value) -> Result<Value, PluginError> {
        self.call(name, args)
    }

    fn stream(&self, name: &str) -> Option<Sample> {
        let streams = &self.core.store.manifest().streams;
        let index = streams.iter().position(|(n, _)| n == name)?;
        let cell = &self.core.streams[index];
        match &streams[index].1.kind {
            StreamKind::Value(Type::Number(_)) => cell.read_level().map(|v| Sample::Value(v.into())),
            StreamKind::Value(_) => None,
            StreamKind::Anchor { fields, .. } => cell.read_anchor().map(|m| Sample::Anchor(anchor(&self.core, fields, &m))),
            StreamKind::Bins { .. } => self.core.bins[index].as_ref()?.read(padlane_link::now_ns()).map(Sample::Bins),
        }
    }

    fn stream_wanted(&self, name: &str, on: bool) {
        let index = self.core.store.manifest().streams.iter().position(|(n, _)| n == name);
        if let Some(cell) = index.and_then(|i| self.core.bins[i].as_ref()) {
            cell.want(on);
        }
    }

    fn joined(&self, sender: Sender) {
        *lock(&self.post.0) = Some(sender);
    }
}

fn anchor(core: &Core, fields: &[(String, Field)], m: &Moving) -> Anchor {
    let named = |v: &[f64; MAX_FIELDS]| core.named_fields(fields, v);
    Anchor {
        pos: m.pos,
        per_sec: m.per_sec,
        at_ns: m.at_ns,
        running: m.running,
        length: Some(m.length).filter(|l| *l != 0.0),
        fields: named(&m.fields),
        next: m.next.map(|n| Next { at_ns: n.at_ns, pos: n.pos, fields: named(&n.fields) }),
    }
}
