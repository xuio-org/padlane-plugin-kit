//! Clicks on the sample at which its trigger is pressed, for the test of the part `beats`.
use padlane_plugin::model::{Class, Manifest, Press};
use padlane_plugin::{Audio, Context, Plugin, Setup, Trigger};

struct Click(Trigger);

impl Plugin for Click {
    type Control = ();
    fn manifest() -> Manifest {
        Manifest::new("org.example.click", "Click", "0.1.0", Class::Effect).trigger("click", Press::new().automate())
    }
    fn new(setup: &Setup) -> (Self, ()) {
        (Click(setup.trigger("click")), ())
    }
    fn process(&mut self, audio: &mut Audio, ctx: &mut Context) {
        for sample in ctx.presses(&self.0) {
            audio.left[sample] = 1.0;
            audio.right[sample] = 1.0;
        }
    }
}

padlane_plugin::export_vst3!(Click);
