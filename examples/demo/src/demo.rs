//! Lets the sound through and has one of everything a manifest can hold.
use padlane_plugin::model::{Code, Manifest, PluginError, Value, Wave};
use padlane_plugin::window::{self, egui, Window};
use padlane_plugin::{Anchor, Audio, Context, Control, Data, Event, Level, Moving, Next, Number, Plugin, Setup, Switch, Trigger};
use padlane_plugin::{Scope, ScopeLook, Spectrum, SpectrumLook};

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
    spectrum: Spectrum,
    scope: Scope,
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
            spectrum: setup.spectrum("spectrum", &SpectrumLook::default()),
            scope: setup.scope("scope", &ScopeLook::default()),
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
        self.spectrum.feed(audio.left, audio.right);
        self.scope.feed(audio.left, audio.right);
    }

    fn window(setup: &Setup) -> Window {
        let (engage, depth, rate) = (setup.switch("engage"), setup.number("depth"), setup.choice("rate"));
        let (slot, roll, fill) = (setup.number("slot"), setup.trigger("roll"), setup.hold("fill"));
        let spectrum = setup.bins("spectrum");
        Window::new([320.0, 250.0], move |ui| {
            ui.heading("Link Demo");
            window::connection(ui);
            ui.separator();
            window::switch(ui, &engage, "Engage");
            window::slider(ui, &depth, "Depth");
            window::choice(ui, &rate, "Rate");
            slots(ui, &slot);
            ui.horizontal(|ui| {
                window::button(ui, &roll, "Roll");
                window::hold(ui, &fill, "Fill");
            });
            window::bins(ui, &spectrum, 60.0);
        })
        .resizable([320.0, 250.0], [640.0, 500.0])
    }
}

/// A control of our own: eight boxes in a row. Click one, or drag across them.
fn slots(ui: &mut egui::Ui, slot: &Number) {
    let (area, response) = ui.allocate_exact_size(egui::vec2(192.0, 20.0), egui::Sense::click_and_drag());
    let width = area.width() / 8.0;
    if let Some(mouse) = response.interact_pointer_pos() {
        let new = ((mouse.x - area.left()) / width).floor().clamp(0.0, 7.0) as f64;
        if new != slot.get() {
            window::change(&response, slot, new);
        }
    }
    let look = ui.visuals();
    for i in 0..8 {
        let place = egui::Rect::from_min_size(area.min + egui::vec2(i as f32 * width, 0.0), egui::vec2(width - 4.0, area.height()));
        let colour = if i as f64 == slot.get() { look.selection.bg_fill } else { look.widgets.inactive.bg_fill };
        ui.painter().rect_filled(place, 3.0, colour);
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
    // In the order of the manifest.
    let fields = |pass: f64| {
        let mut fields = Moving::default().fields;
        fields[..2].copy_from_slice(&[slot, pass]);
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
