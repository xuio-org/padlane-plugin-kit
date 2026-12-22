//! A volume knob with a button that ducks the sound, a button that mutes it, and a level meter.
use padlane_plugin::model::{Class, Manifest, Press, Stream, Type};
use padlane_plugin::{export_vst3, Audio, Context, Hold, Level, Number, Plugin, Setup, Trigger};

/// How long the sound takes to come back after a duck, in seconds.
const DUCK: f32 = 0.25;
/// How long muting takes, in seconds. Without it there would be a click.
const FADE: f32 = 0.005;

struct MyGain {
    // The handles to what the manifest names.
    gain: Number,
    duck: Trigger,
    mute: Hold,
    level: Level,

    // What the sound remembers from one sample to the next.
    muted: bool,
    /// 0 = silent because of mute, 1 = open.
    open: f32,
    /// 0 = just ducked, 1 = back at full level.
    back: f32,
}

impl Plugin for MyGain {
    /// No commands, so there is no second half.
    type Control = ();

    fn manifest() -> Manifest {
        // The id is the identity of the plugin. Saved songs look for it, so choose it once and keep it.
        Manifest::new("com.example.my-gain", "My Gain", env!("CARGO_PKG_VERSION"), Class::Effect)
            .vendor("Example")
            .value("gain", Type::number(0.0, 1.0).unit("%").value().default(1.0).label("Gain").automate())
            .trigger("duck", Press::new().label("Duck").automate())
            .hold("mute", Press::new().label("Mute").automate())
            .stream("level", Stream::new(Type::number(0.0, 1.0)).hz(30.0))
    }

    fn new(setup: &Setup) -> (Self, ()) {
        let mute = setup.hold("mute");
        let muted = mute.is_on();
        let plugin = MyGain {
            gain: setup.number("gain"),
            duck: setup.trigger("duck"),
            level: setup.level("level"),
            mute,
            muted,
            open: if muted { 0.0 } else { 1.0 },
            back: 1.0,
        };
        (plugin, ())
    }

    fn process(&mut self, audio: &mut Audio, ctx: &mut Context) {
        let mut ducks = ctx.presses(&self.duck).peekable();
        let mut mutes = ctx.edges(&self.mute).peekable();
        let fade = 1.0 / (FADE * ctx.sample_rate as f32);
        let recover = 1.0 / (DUCK * ctx.sample_rate as f32);
        let mut peak = 0.0f32;

        for i in 0..audio.frames() {
            while ducks.next_if_eq(&i).is_some() {
                self.back = 0.0;
            }
            while let Some(edge) = mutes.next_if(|edge| edge.sample == i) {
                self.muted = edge.on;
            }
            self.open = (self.open + if self.muted { -fade } else { fade }).clamp(0.0, 1.0);
            self.back = (self.back + recover).min(1.0);

            let gain = ctx.at(&self.gain, i) as f32 * self.open * self.back;
            audio.left[i] *= gain;
            audio.right[i] *= gain;
            peak = peak.max(audio.left[i].abs()).max(audio.right[i].abs());
        }
        self.level.set(peak.min(1.0) as f64);
    }
}

export_vst3!(MyGain);

#[cfg(test)]
mod tests {
    use super::*;
    use padlane_plugin_test::{Host, Render, Script};

    /// A mistake in the manifest would only show as a plugin that Live can't open.
    #[test]
    fn the_manifest_is_right() {
        assert_eq!(MyGain::manifest().validate(), Ok(()));
    }

    /// Plays half a second at half the gain. If `new` asks for a name that the manifest doesn't have, the plugin lets
    /// the sound pass unchanged: Live wouldn't say anything, but this test does.
    #[test]
    fn the_gain_changes_the_sound() {
        let script = r#"{"steps": [{"at": 0, "do": "param", "name": "Gain", "value": 0.5}]}"#;
        let how = Render { script: Some(Script::parse(script).unwrap()), ..Default::default() };
        let input = padlane_plugin_test::Audio { sample_rate: 48000.0, channels: vec![vec![0.8; 24000]; 2] };
        let output = Host::inside(GetPluginFactory).unwrap().render(&how, Some(&input)).unwrap().audio;
        for channel in output.channels {
            let last = channel[23999];
            assert!((last - 0.4).abs() < 0.001, "{last} instead of 0.4");
        }
    }

    /// build.sh writes the name and the id into the bundle.
    #[test]
    fn build_sh_has_the_same_name_and_id() {
        let (script, manifest) = (include_str!("../build.sh"), MyGain::manifest());
        assert!(script.contains(&format!("NAME=\"{}\"\n", manifest.name)), "NAME in build.sh");
        assert!(script.contains(&format!("ID=\"{}\"\n", manifest.kind)), "ID in build.sh");
    }
}
