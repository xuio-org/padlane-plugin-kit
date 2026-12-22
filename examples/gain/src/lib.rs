//! The smallest plugin: one knob.
use padlane_plugin::model::{Class, Manifest, Type};
use padlane_plugin::{export_vst3, Audio, Context, Control, Number, Plugin, Setup};

struct Gain {
    gain: Number,
}

/// The half that answers commands. This plugin has none.
struct NoCommands;
impl Control for NoCommands {}

impl Plugin for Gain {
    type Control = NoCommands;

    fn manifest() -> Manifest {
        Manifest::new("org.example.tiny-gain", "Tiny Gain", "0.1.0", Class::Effect)
            .value("gain", Type::number(0.0, 1.0).unit("%").value().default(1.0).automate())
    }

    fn new(setup: &Setup) -> (Self, NoCommands) {
        (Gain { gain: setup.number("gain") }, NoCommands)
    }

    fn process(&mut self, audio: &mut Audio, ctx: &mut Context) {
        for i in 0..audio.left.len() {
            let gain = ctx.at(&self.gain, i) as f32;
            audio.left[i] *= gain;
            audio.right[i] *= gain;
        }
    }
}

export_vst3!(Gain);
