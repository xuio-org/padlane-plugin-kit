//! A plugin that writes down what `process` gets.
#![allow(dead_code)]
use padlane_plugin::model::{Class, Command, CommandClass, Manifest, PluginError, Press, Type, Value};
use padlane_plugin::shared::Shared;
use padlane_plugin::{Audio, Change, Choice, Context, Control, Data, Grid, Hold, Number, Plugin, Setup, Trigger};
use std::cell::RefCell;

/// Samples count from the first block on.
#[derive(Clone, Debug, PartialEq)]
pub enum Seen {
    Kick(usize),
    Grip(usize, bool),
    Note(usize, bool, u8, f32),
    Line(usize, i64),
    Change(usize, Change),
}

thread_local! {
    /// `process` runs on the thread of the test, so every test has its own list.
    static SEEN: RefCell<Vec<Seen>> = const { RefCell::new(Vec::new()) };
    static PIECES: RefCell<Vec<usize>> = const { RefCell::new(Vec::new()) };
}
pub fn seen() -> Vec<Seen> {
    SEEN.take()
}
/// How long the pieces were.
pub fn pieces() -> Vec<usize> {
    PIECES.take()
}

pub struct Probe<const INSTRUMENT: bool> {
    gain: Number,
    mode: Choice,
    kick: Trigger,
    grip: Hold,
    boom: Trigger,
    offset: Shared<f32>,
    at: usize,
}

/// Does what `go` asks for, because these tests have nobody else who could change something from outside Live.
pub struct Behind {
    go: Number,
    gain: Number,
    kick: Trigger,
    offset: Data,
    own: Number,
}
pub const SET_GAIN: f64 = 0.1;
pub const PRESS_KICK: f64 = 0.2;
pub const PUT_OFFSET: f64 = 0.3;
/// Changes `own`, as a plugin does by itself while it plays.
pub const COUNT_OWN: f64 = 0.4;

impl<const INSTRUMENT: bool> Plugin for Probe<INSTRUMENT> {
    type Control = Behind;
    fn manifest() -> Manifest {
        Manifest::new("org.example.probe", "Probe", "0.1.0", if INSTRUMENT { Class::Instrument } else { Class::Effect })
            .value("gain", Type::number(0.0, 1.0).value().default(1.0).automate())
            .value("mode", Type::choice(["a", "b", "c"]).value().automate())
            .value("go", Type::int(0, 10).value().automate().dont_save())
            .value("offset", Type::list(Type::number(0.0, 1.0), 4).value())
            .value("own", Type::int(0, 100).value().read_only().dont_save())
            .command("move", Command::new(CommandClass::Edit))
            .command("moveLater", Command::new(CommandClass::Edit))
            .trigger("kick", Press::new().automate())
            .trigger("boom", Press::new().automate())
            .hold("grip", Press::new().automate())
    }
    fn new(setup: &Setup) -> (Self, Behind) {
        let (gain, kick, offset) = (setup.number("gain"), setup.trigger("kick"), setup.data("offset"));
        let sum = |v: &Value| v.as_list().unwrap_or(&[]).iter().filter_map(Value::as_f64).sum::<f64>() as f32;
        let probe = Probe {
            gain: gain.clone(),
            mode: setup.choice("mode"),
            kick: kick.clone(),
            grip: setup.hold("grip"),
            boom: setup.trigger("boom"),
            offset: offset.reader(sum),
            at: 0,
        };
        (probe, Behind { go: setup.number("go"), gain, kick, offset, own: setup.number("own") })
    }
    fn process(&mut self, audio: &mut Audio, ctx: &mut Context) {
        if ctx.presses(&self.boom).next().is_some() {
            panic!("boom");
        }
        let at = self.at;
        PIECES.with_borrow_mut(|p| p.push(audio.frames()));
        SEEN.with_borrow_mut(|seen| {
            if ctx.transport.change != Change::None {
                seen.push(Seen::Change(at + ctx.transport.change_sample, ctx.transport.change));
            }
            seen.extend(ctx.presses(&self.kick).map(|s| Seen::Kick(at + s)));
            seen.extend(ctx.edges(&self.grip).map(|e| Seen::Grip(at + e.sample, e.on)));
            seen.extend(ctx.notes().map(|n| Seen::Note(at + n.sample, n.on, n.pitch, n.velocity)));
            seen.extend(ctx.transport.crossings(Grid::steps(16)).map(|c| Seen::Line(at + c.sample, c.step)));
        });
        if ctx.presses(&self.kick).next().is_some() {
            ctx.set(&self.mode, 2.0);
        }
        let offset = *self.offset.get();
        for i in 0..audio.frames() {
            let gain = ctx.at(&self.gain, i) as f32;
            audio.left[i] = audio.left[i] * gain + offset;
            audio.right[i] = audio.right[i] * gain + offset;
        }
        self.at += audio.frames();
    }
}

impl Control for Behind {
    fn changed(&mut self, name: &str) {
        if name != "go" {
            return;
        }
        match self.go.get() as i64 {
            1 => self.gain.set(0.25),
            2 => self.kick.press(),
            3 => self.offset.put(vec![0.25, 0.5]).unwrap(),
            4 => self.own.set(self.own.get() + 1.0),
            _ => {}
        }
    }
    /// `move`, and `moveLater`, which answers first and moves in a thread of its own.
    fn command(&mut self, name: &str, _args: &Value) -> Result<Value, PluginError> {
        if name == "moveLater" {
            let offset = self.offset.clone();
            std::thread::spawn(move || {
                std::thread::sleep(std::time::Duration::from_millis(50));
                offset.put(vec![0.75]).unwrap();
            });
            return Ok(Value::Null);
        }
        self.offset.put(vec![0.125])?;
        Ok(Value::Null)
    }
}
