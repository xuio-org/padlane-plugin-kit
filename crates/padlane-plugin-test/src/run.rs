//! Keeps a plugin running in real time, for as long as somebody wants to talk to it through the link.

use std::sync::atomic::Ordering::Relaxed;
use std::time::Duration;

use crate::endurance::{play, Shared};
use crate::{err, system, Host, Result, Script, Setup};

/// What to run.
#[derive(Debug, Clone, PartialEq)]
pub struct Run {
    /// The plugin in the bundle; `None` = the first one.
    pub class: Option<String>,
    /// Number of instances. Each is on a track of its own: "Track 1", "Track 2", …
    pub count: usize,
    /// Samples per block. 512 at 48000 Hz is a block every 10.7 ms.
    pub block: usize,
    /// Samples per second.
    pub sample_rate: f64,
    /// Beats per minute.
    pub tempo: f64,
    /// Does the transport move?
    pub playing: bool,
}

impl Default for Run {
    fn default() -> Self {
        Run { class: None, count: 1, block: 512, sample_rate: 48000.0, tempo: 120.0, playing: true }
    }
}

/// Plays until `go_on` says no, then removes the instances, so that they say goodbye. Call it on the main thread:
/// plugins leave work there, as in a DAW.
///
/// The sound is noise with a hit every quarter of a second.
pub fn run(host: &Host, how: &Run, mut go_on: impl FnMut() -> bool) -> Result<()> {
    let above_zero = |x: f64| x.is_finite() && x > 0.0;
    if how.count == 0 || how.block == 0 || !above_zero(how.sample_rate) || !above_zero(how.tempo) {
        return Err(err("Instances, block size, sample rate and tempo must be above 0."));
    }
    let setup = Setup { sample_rate: how.sample_rate, max_block: how.block, offline: false, strict: false };
    let mut plugins = Vec::new();
    for i in 1..=how.count {
        let mut plugin = host.instance_of(how.class.as_deref())?;
        // Before the start, as a DAW does it: the plugin tells its track with the first message.
        plugin.set_track(&format!("Track {i}"), i as i64, 0x3366FF);
        plugin.activate(&setup)?;
        plugins.push(plugin);
    }
    let script = Script { bpm: how.tempo, playing: how.playing, ..Script::default() };
    let shared = Shared::default();
    let plugins = std::thread::scope(|s| {
        let audio = s.spawn(|| play(plugins, (how.block, how.sample_rate), &script, &shared));
        while go_on() && !audio.is_finished() {
            system::run_main_queue(Duration::from_millis(20));
        }
        shared.stop.store(true, Relaxed);
        // The instances come back, so that they end on the thread that made them.
        audio.join()
    });
    plugins.map(drop).map_err(|_| err("The audio thread broke down."))
}
