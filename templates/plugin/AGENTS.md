# How to work on this plugin

A VST3 plugin for macOS in Rust, built with `padlane-plugin`. All of it is in `src/lib.rs`.

## Commands

- `cargo test` checks the manifest, plays a sound through the plugin, and checks that `build.sh` has the same name
  and id. Run it after every change. When you change what the plugin does to the sound, change that test with it.
- `./build.sh` makes `target/bundle/<NAME>.vst3`. `--universal` builds for Intel Macs too.
- `./build.sh --install` copies it to Live's plugin folder. Ask the person before you run it.
- Live must be restarted to load a new build. Don't quit Live yourself: ask the person.

## How a plugin is built

- `manifest()` names everything the plugin has. It must be the same on every call.
- `new()` gets the handles by name and makes all memory. It runs when Live switches the plugin on, not while Live
  looks for plugins. A name that is not in the manifest panics there; the sound then passes through unchanged.
- `process()` makes the sound. It runs on the audio thread.
- `Control` is the other half, on its own thread: commands, files, slow work. Use `()` if there is none.

| In the manifest | Handle | In `process` | In `Control` |
|---|---|---|---|
| `.value(..)` number, int | `setup.number` | `ctx.at(&h, i)`, `ctx.set(&h, v)` | `h.get()`, `h.set(v)` |
| `.value(..)` bool | `setup.switch` | `ctx.at(&h, i) > 0.5`, `ctx.set(&h, 0.0 or 1.0)` | `h.is_on()`, `h.set(on)` |
| `.value(..)` choice | `setup.choice` | `ctx.at(&h, i) as usize`, `ctx.set(&h, index)` | `h.index()`, `h.set(index)` |
| `.value(..)` text, list, object | `setup.data` | a `reader`, see below | `h.get()`, `h.put(v)`, `h.update(..)` |
| `.trigger(..)` | `setup.trigger` | `ctx.presses(&h)` | `h.press()` |
| `.hold(..)` | `setup.hold` | `ctx.edges(&h)`, `h.is_on()` | `h.is_on()` |
| `.event(..)` | `setup.event` | `ctx.emit(&h, &[..])` | `h.send(value)` |
| `.stream(..)` number | `setup.level` | `h.set(v)` | `h.set(v)` |
| `.stream(..)` anchor | `setup.anchor` | `h.set(&moving)` | `h.set(&moving)` |
| `.stream(..)` bins | `setup.spectrum`, `setup.scope`, `setup.bins` | `h.feed(left, right)`; own points: `h.set(&points)` | own points: `h.set(&points)` |

`.automate()` makes a number, int, bool, choice, trigger or hold a parameter in Live. Every value is saved with the
song unless it has `.dont_save()`. A value that only shows what is playing right now gets `.dont_save()`, otherwise
Live asks to save after every playback.

## Rules for `process`

- No new memory: no `Vec::push` beyond the capacity, no `format!`, no `clone()` of a `Vec` or `String`. Make
  buffers in `new`, with `setup.max_block` and `setup.sample_rate`.
- No files, no locks, no `println!`, no waiting.
- It gets at most `setup.max_block` samples, and often fewer. Use `audio.frames()`.
- Every sample number counts from the start of this piece. Handle presses at their sample, as in `src/lib.rs`.
- Read switches and choices with `ctx.at(&h, i)` too, not only knobs. Then automation acts at its exact sample;
  `is_on()` and `index()` give the newest value, for the whole block.
- Read the song position from `ctx.transport`. For things on the beat use `ctx.transport.crossings(grid)`: it finds
  every line exactly once, also across loops.
- Fade over a few milliseconds when something is switched, or it clicks.
- A panic in `process` doesn't end Live: the sound passes through and the plugin is built again. Still fix it.
- When the sample rate changes, both halves are built again and recordings are lost. Write `rebuild` to keep them.

## Padlane

- The plugin connects to Padlane by itself and waits until somebody approves it in Padlane Host.
- Padlane can send a value, a press or a hold ahead, for a position of the song. You write nothing for that:
  `ctx.presses`, `ctx.edges` and `ctx.at` show it on the exact sample, across tempo changes and loops, as with Live's
  automation. The value changes only then. `get()` shows the new one from the start of that block, so use `ctx.at`
  where the sample counts. Text, lists, colours and commands can't be sent ahead.
- A command that may take longer than about 50 ms answers at once, works in a thread of the plugin's own and reports
  with an event. Switching the plugin off waits for a running command.
- Work in a `Worker` that can take longer than about 50 ms asks `clip.cancelled()` between chunks and returns early.

## A spectrum or an oscilloscope

- In the manifest: `.stream("spectrum", Stream::bins(256, -90.0, 0.0).unit("dB"))` or
  `.stream("scope", Stream::bins(256, -1.0, 1.0))`. The first number is how many points it has, 1 to 1024.
- In `new`: `setup.spectrum("spectrum", &SpectrumLook::default())` or `setup.scope("scope", &ScopeLook::default())`.
- In `process`, after the sound is made: `self.spectrum.feed(audio.left, audio.right)`. It only copies, and only
  while somebody looks. The picture is calculated on another thread.
- In the window: `let spectrum = setup.bins("spectrum")` in `window()`, then `window::bins(ui, &spectrum, 60.0)`.
- Any other row of points: `setup.bins("name")`, then `h.set(&points)` in the unit of the manifest. Ask
  `h.is_wanted()` first if the points take work.

## The window

- Without any code the plugin has a small window with its name and the connection to Padlane.
- For your own, write `fn window(setup: &Setup) -> Window` in `impl Plugin`, as in the bigger example below. It gets
  the handles by name, as `new` does, and draws with `egui` (`padlane_plugin::window::egui`).
- `window::slider`, `switch`, `choice`, `button` (a trigger) and `hold` show a handle and change it. Live records
  changed values and can undo them, but not a press of `button` or `hold`. `window::connection(ui)` shows the
  connection to Padlane.
- For a control that you paint yourself, call `window::change(&response, &handle, new)` when somebody moved it. Don't
  use `h.set(..)` in the window.
- Everything in it runs on Live's main thread, up to 30 times a second: no files, no waiting, no long calculations.
- A window has one size, unless you add `.resizable(smallest, largest)`.
- Look at it without Live: `./build.sh`, then in the folder of the kit
  `cargo run -p padlane-plugin-test -- picture <path to the .vst3> window.png`, and again with `--dark`.
- A plugin without any window: `default-features = false, features = ["padlane"]` for `padlane-plugin` in `Cargo.toml`.

## Rules for the manifest

- Don't change the plugin id or the name of a value, trigger or hold once songs are saved with them. Live's
  automation and the saved state find them by name. Change `.label(..)` instead.
- Don't change the range, step, curve or options of an automated value once a song uses it: Live saves its automation
  as a place between 0 and 1, which would then mean something else. Add a new value instead.
- The fields of an anchor go into `Moving` by position, in the order in which the manifest declares them.
- Names are lower case. If the test says that a name is wrong, it also says why.

## Limits

- Stereo in and out only. Mono and surround tracks are refused, side chains don't exist.
- An instrument gets notes (`ctx.notes()`), but no pitch bend and no controllers.
- A trigger acts when its parameter goes up, not when it comes down. A controller button mapped as a toggle in Live
  may fire only every second press (not measured yet). Map it as a momentary button.

## A bigger example

An instrument that clicks on a pattern of steps and on every note. It uses a list that a command changes, a switch,
a choice, an event, the song position, and a window of its own.

```rust
use padlane_plugin::model::{Class, Code, Command, CommandClass, Event as EventDef, Manifest, PluginError, Type, Value};
use padlane_plugin::shared::Shared;
use padlane_plugin::window::{self, Window};
use padlane_plugin::{Audio, Choice, Context, Control, Data, Event, Grid, Plugin, Setup, Switch};

const STEPS: usize = 16;

struct Clicker {
    on: Switch,
    sound: Choice,
    played: Event,
    /// The pattern as `process` needs it.
    pattern: Shared<[bool; STEPS]>,
    /// Loudness of the click that is sounding.
    click: f32,
    phase: f32,
}

/// The half that is not in a hurry.
struct Behind {
    pattern: Data,
}

impl Plugin for Clicker {
    type Control = Behind;

    fn manifest() -> Manifest {
        Manifest::new("com.example.clicker", "Clicker", "0.1.0", Class::Instrument)
            .value("on", Type::Bool.value().default(true).automate())
            .value("sound", Type::choice(["low", "high"]).value().automate())
            .value("pattern", Type::list(Type::Bool, STEPS).value())
            .command("flip", Command::new(CommandClass::Edit).arg("step", Type::int(0, STEPS as i64 - 1).required()))
            .event("played", EventDef::new().field("step", Type::int(0, STEPS as i64 - 1).required()))
    }

    fn new(setup: &Setup) -> (Self, Behind) {
        let pattern = setup.data("pattern");
        // Runs now and after every change, beside the audio thread. `process` gets the finished result.
        let reader = pattern.reader(|v| {
            let list = v.as_list().unwrap_or(&[]);
            std::array::from_fn(|i| list.get(i).and_then(Value::as_bool).unwrap_or(false))
        });
        let plugin = Clicker {
            on: setup.switch("on"),
            sound: setup.choice("sound"),
            played: setup.event("played"),
            pattern: reader,
            click: 0.0,
            phase: 0.0,
        };
        (plugin, Behind { pattern })
    }

    fn process(&mut self, audio: &mut Audio, ctx: &mut Context) {
        let pattern = *self.pattern.get();
        let mut lines = ctx.transport.crossings(Grid::steps(STEPS as u32)).peekable();
        let mut notes = ctx.notes().peekable();

        for i in 0..audio.frames() {
            while let Some(line) = lines.next_if(|line| line.sample == i) {
                if ctx.at(&self.on, i) > 0.5 && pattern[line.step as usize % STEPS] {
                    self.click = 0.5;
                    ctx.emit(&self.played, &[line.step as f64]);
                }
            }
            while let Some(note) = notes.next_if(|note| note.sample == i) {
                if note.on {
                    self.click = note.velocity;
                }
            }
            let hz = [440.0, 880.0][ctx.at(&self.sound, i) as usize];
            let turn = hz / ctx.sample_rate as f32;
            let s = (self.phase * std::f32::consts::TAU).sin() * self.click;
            self.phase = (self.phase + turn).fract();
            self.click *= 0.999;
            audio.left[i] = s;
            audio.right[i] = s;
        }
    }

    fn window(setup: &Setup) -> Window {
        let (on, sound) = (setup.switch("on"), setup.choice("sound"));
        Window::new([260.0, 130.0], move |ui| {
            ui.heading("Clicker");
            window::switch(ui, &on, "On");
            window::choice(ui, &sound, "Sound");
            window::connection(ui);
        })
    }
}

impl Control for Behind {
    fn command(&mut self, name: &str, args: &Value) -> Result<Value, PluginError> {
        match name {
            "flip" => {
                let step = args["step"].as_i64().unwrap_or(0) as usize;
                self.pattern.update(|v| {
                    let mut list = v.as_list().unwrap_or(&[]).to_vec();
                    list.resize(STEPS, Value::Bool(false));
                    list[step] = Value::Bool(!list[step].as_bool().unwrap_or(false));
                    *v = Value::List(list);
                })?;
                Ok(Value::Null)
            }
            _ => Err(PluginError::new(Code::UnknownName, format!("There is no command {name}."))),
        }
    }
}

assert_eq!(Clicker::manifest().validate(), Ok(()));
```
