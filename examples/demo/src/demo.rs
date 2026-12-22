//! Lets the sound through and has one of everything a manifest can hold.
use padlane_plugin::model::{Code, Manifest, PluginError, Value, Wave};
use padlane_plugin::{Anchor, Audio, Context, Control, Data, Event, Level, Moving, Next, Number, Plugin, Setup, Switch, Trigger};

/// Length of the loop that the playhead shows, in beats.
const LOOP: f64 = 4.0;
const STEPS: usize = 16;

pub struct Demo {
    roll: Trigger,
    rolls: Number,
    rolled: Event,
    slot: Number,
    level: Level,
    playhead: Anchor,
}

pub struct Behind {
    pattern: Data,
    frozen: Switch,
    rolls: Number,
    wave: Data,
}

impl Plugin for Demo {
    type Control = Behind;

    /// Read from the contract, so that there is only one. Your own plugin builds it with `Manifest::new`.
    fn manifest() -> Manifest {
        Manifest::from_json(include_str!("../../../contract/demo.manifest.json")).expect("the contract has a right manifest")
    }

    fn new(setup: &Setup) -> (Self, Behind) {
        let rolls = setup.number("rolls");
        let demo = Demo {
            roll: setup.trigger("roll"),
            rolls: rolls.clone(),
            rolled: setup.event("rolled"),
            slot: setup.number("slot"),
            level: setup.level("level"),
            playhead: setup.anchor("playhead"),
        };
        let pattern = setup.data("pattern");
        // A new list has no entries. This one always has 16.
        pattern.update(fill_up).expect("16 times -1 fits");
        (demo, Behind { pattern, frozen: setup.switch("frozen"), rolls, wave: setup.data("loop") })
    }

    fn process(&mut self, audio: &mut Audio, ctx: &mut Context) {
        for _ in ctx.presses(&self.roll) {
            ctx.set(&self.rolls, self.rolls.get() + 1.0);
            ctx.emit(&self.rolled, &[self.rolls.get()]);
        }
        let peak = audio.left.iter().chain(&*audio.right).fold(0.0f32, |peak, s| peak.max(s.abs()));
        self.level.set(peak as f64);
        self.playhead.set(&playhead(ctx, self.slot.get()));
    }
}

fn fill_up(pattern: &mut Value) {
    if let Value::List(steps) = pattern {
        steps.resize(STEPS, Value::Int(-1));
    }
}

/// Where the loop is at the first sample, and in its last beat also what comes after it.
fn playhead(ctx: &Context, slot: f64) -> Moving {
    let t = ctx.transport;
    let (pass, pos) = (t.beats.div_euclid(LOOP), t.beats.rem_euclid(LOOP));
    let per_sec = if t.playing { t.tempo / 60.0 } else { 0.0 };
    let at_ns = ctx.at_ns(0);
    // In the order of the manifest, which is alphabetical because it was read from JSON.
    let fields = |pass: f64| {
        let mut fields = Moving::default().fields;
        fields[..2].copy_from_slice(&[pass, slot]);
        fields
    };
    let next = (t.playing && pos >= LOOP - 1.0).then(|| {
        let nanos = (LOOP - pos) / per_sec * 1e9;
        Next { at_ns: at_ns + nanos as u64, pos: 0.0, fields: fields(pass + 1.0) }
    });
    Moving { pos, per_sec, at_ns, running: t.playing, length: LOOP, fields: fields(pass), next }
}

impl Control for Behind {
    fn command(&mut self, name: &str, args: &Value) -> Result<Value, PluginError> {
        match name {
            "paint" => {
                let steps = args["steps"].as_list().unwrap_or(&[]);
                if steps.is_empty() {
                    return Err(PluginError::own("empty", "There are no steps to paint."));
                }
                let mut changed = 0i64;
                self.pattern.update(|pattern| {
                    fill_up(pattern); // a state saved before the first start has none
                    let Value::List(pattern) = pattern else { return };
                    for step in steps.iter().filter_map(Value::as_i64) {
                        if let Some(old) = pattern.get_mut(step as usize).filter(|old| **old != args["slice"]) {
                            *old = args["slice"].clone();
                            changed += 1;
                        }
                    }
                })?;
                Ok(Value::object([("changed", changed)]))
            }
            "freeze" => {
                self.frozen.set(args["on"].as_bool().unwrap_or(false));
                Ok(Value::Null)
            }
            "peek" => Ok(Value::object([("rolls", self.rolls.get() as i64)])),
            "boom" => panic!("boom, as asked"),
            "capture" => {
                self.wave.put(Value::Wave(Wave::from_levels(LOOP, 1, &[(-1.0, 1.0); 8])))?;
                Ok(Value::Null)
            }
            _ => Err(PluginError::new(Code::UnknownName, format!("There is no command {name}."))),
        }
    }
}
