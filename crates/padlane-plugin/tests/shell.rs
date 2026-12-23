//! The shell through its VST3 interfaces: what a DAW sends and what `process` gets of it.
mod host;
mod probe;
use host::{Input, Library, Loaded};
use probe::*;
use std::time::{Duration, Instant};
use vst3::Steinberg::Vst::ProcessContext_::StatesAndFlags_::*;
use vst3::Steinberg::Vst::*;
use vst3::Steinberg::*;

type Effect = Probe<false>;
type Instrument = Probe<true>;

fn effect(max_block: i32) -> Loaded {
    let plugin = Library::inside::<Effect>().create();
    plugin.start(48_000.0, max_block);
    plugin
}

fn play(plugin: &Loaded, frames: usize, input: Input) -> ([Vec<f32>; 2], host::Moves) {
    let ones = vec![1.0; frames];
    plugin.block([&ones, &ones], input)
}

fn points(points: &[(ParamID, i32, f64)]) -> Input {
    Input { points: points.to_vec(), ..Input::default() }
}

/// Plays short blocks until it is so.
fn until(plugin: &Loaded, mut done: impl FnMut(&[Vec<f32>; 2]) -> bool) {
    let since = Instant::now();
    while !done(&play(plugin, 64, Input::default()).0) {
        assert!(since.elapsed() < Duration::from_secs(5), "it never came");
        std::thread::sleep(Duration::from_millis(1));
    }
}

/// 120 bpm, 4/4, at 48 kHz: a sixteenth is 6000 samples.
fn song(beats: f64) -> ProcessContext {
    // SAFETY: plain numbers.
    let mut c: ProcessContext = unsafe { std::mem::zeroed() };
    c.state = kPlaying | kTempoValid | kProjectTimeMusicValid | kBarPositionValid | kTimeSigValid;
    (c.sampleRate, c.tempo, c.timeSigNumerator, c.timeSigDenominator) = (48_000.0, 120.0, 4, 4);
    (c.projectTimeMusic, c.barPositionMusic) = (beats, (beats / 4.0).floor() * 4.0);
    c
}

#[test]
fn automation_is_exact_and_presses_come_once() {
    let plugin = effect(512);
    let [gain, mode, kick, grip] = ["gain", "mode", "kick", "grip"].map(|t| plugin.param(t));
    let input = points(&[(gain, 0, 0.0), (gain, 100, 1.0), (kick, 7, 1.0), (kick, 8, 0.0), (kick, 90, 1.0), (grip, 30, 1.0), (grip, 60, 0.0)]);
    let (sound, moves) = play(&plugin, 128, input);
    for (i, s) in sound[0].iter().enumerate() {
        assert!((s - (i as f32 / 100.0).min(1.0)).abs() < 1e-5, "sample {i}: {s}");
    }
    assert_eq!(seen(), [Seen::Kick(7), Seen::Kick(90), Seen::Grip(30, true), Seen::Grip(60, false)]);
    // The plugin turned the choice to its last option, and says so to the host.
    assert_eq!(moves, [(mode, vec![(0, 1.0)])]);
    assert_eq!(plugin.value(mode), 1.0);
    // The parameter is still down: no new press.
    play(&plugin, 128, points(&[(kick, 0, 1.0)]));
    assert_eq!(seen(), []);
}

/// A host may send more samples than it said. The pieces then have to show the same as one long block.
#[test]
fn a_block_that_is_too_long_comes_in_pieces_and_nothing_is_lost() {
    let run = |max_block: i32| {
        let plugin = effect(max_block);
        let [gain, kick, grip] = ["gain", "kick", "grip"].map(|t| plugin.param(t));
        let mut sound = Vec::new();
        // Two bars and a half, with a jump back from the end of the second bar.
        for (n, beats) in [0.0, 2.0, 4.0, 6.0, 0.0].into_iter().enumerate() {
            let mut input = Input { context: Some(song(beats)), ..Input::default() };
            input.points = vec![(gain, 0, 0.2), (gain, 47_000, 0.9), (kick, 9_999, 1.0), (kick, 10_000, 0.0), (kick, 44_100, 1.0), (kick, 44_101, 0.0)];
            input.points.push((grip, 700 * n as i32, (n % 2) as f64));
            sound.extend(play(&plugin, 48_000, input).0.concat());
        }
        let mut seen = seen();
        seen.sort_by_key(|s| match s {
            Seen::Change(at, _) => (*at, 0),
            Seen::Kick(at) => (*at, 1),
            Seen::Grip(at, _) => (*at, 2),
            Seen::Note(at, ..) => (*at, 3),
            Seen::Line(at, _) => (*at, 4),
        });
        assert!(pieces().iter().all(|len| *len <= max_block as usize));
        (sound, seen)
    };
    let (whole, pieces) = (run(48_000), run(441));
    assert_eq!(whole.1, pieces.1);
    let lines = whole.1.iter().filter(|s| matches!(s, Seen::Line(..))).count();
    assert_eq!(lines, 40, "sixteen in a bar");
    assert_eq!(whole.1.iter().filter(|s| matches!(s, Seen::Kick(_))).count(), 10);
    assert!(whole.0.iter().zip(&pieces.0).all(|(a, b)| (a - b).abs() < 1e-6));
}

#[test]
fn an_instrument_gets_its_notes_and_no_input() {
    let plugin = Library::inside::<Instrument>().create();
    // SAFETY: plain questions and plain data.
    let note = unsafe {
        assert_eq!(plugin.component.getBusCount(MediaTypes_::kAudio as i32, BusDirections_::kInput as i32), 0);
        assert_eq!(plugin.component.getBusCount(MediaTypes_::kEvent as i32, BusDirections_::kInput as i32), 1);
        |sample: i32, on: bool, pitch: i16, velocity: f32| {
            let mut e: Event = std::mem::zeroed();
            e.sampleOffset = sample;
            if on {
                e.r#type = Event_::EventTypes_::kNoteOnEvent as u16;
                (e.__field0.noteOn.pitch, e.__field0.noteOn.velocity) = (pitch, velocity);
            } else {
                e.r#type = Event_::EventTypes_::kNoteOffEvent as u16;
                e.__field0.noteOff.pitch = pitch;
            }
            e
        }
    };
    plugin.start(48_000.0, 100);
    let events = vec![note(5, true, 60, 0.5), note(150, false, 60, 0.0), note(150, true, 62, 1.0)];
    let (sound, _) = play(&plugin, 256, Input { events, ..Input::default() });
    assert_eq!(sound[0], [0.0; 256], "an instrument starts from silence");
    assert_eq!(seen(), [Seen::Note(5, true, 60, 0.5), Seen::Note(150, false, 60, 0.0), Seen::Note(150, true, 62, 1.0)]);
    assert_eq!(pieces(), [100, 100, 56]);
}

#[test]
fn a_list_reaches_the_sound_through_its_reader_and_is_saved() {
    let plugin = effect(64);
    let (go, gain) = (plugin.param("go"), plugin.param("gain"));
    play(&plugin, 64, points(&[(go, 0, PUT_OFFSET), (gain, 0, 0.0)]));
    until(&plugin, |sound| sound[0] == [0.75; 64]);

    // Into an instance that already plays: the reader follows there too.
    let other = effect(64);
    assert_eq!(play(&other, 64, Input::default()).0[0], [1.0; 64]);
    assert_eq!(other.restore(plugin.save()), kResultOk);
    until(&other, |sound| sound[0] == [0.75; 64]);
}

#[test]
fn a_press_from_the_control_half_is_seen_once() {
    let plugin = effect(64);
    play(&plugin, 64, points(&[(plugin.param("go"), 0, PRESS_KICK)]));
    seen();
    let mut all = Vec::new();
    until(&plugin, |_| {
        all.extend(seen());
        !all.is_empty()
    });
    (0..20).for_each(|_| drop(play(&plugin, 64, Input::default())));
    all.extend(seen());
    assert_eq!(all.len(), 1, "{all:?}");
}

/// The test host marks the output as silent before every block, and checks that the plugin takes the mark away.
#[test]
fn sound_that_passes_through_is_not_marked_as_silent() {
    let plugin = Library::inside::<Effect>().create();
    assert_eq!(play(&plugin, 64, Input::default()).0, [[1.0; 64]; 2], "not started yet, so the sound passes through");
}

/// A plugin that always panics is given up after three new starts. Switching it off and on tries again.
#[test]
fn it_is_rebuilt_three_times_and_then_lets_the_sound_through() {
    let plugin = effect(64);
    let (gain, boom) = (plugin.param("gain"), plugin.param("boom"));
    play(&plugin, 64, points(&[(gain, 0, 0.5)]));
    for _ in 0..3 {
        assert_eq!(play(&plugin, 64, points(&[(boom, 0, 1.0), (boom, 1, 0.0)])).0[0], [1.0; 64]);
        until(&plugin, |sound| sound[0] == [0.5; 64]);
    }
    play(&plugin, 64, points(&[(boom, 0, 1.0), (boom, 1, 0.0)]));
    let since = Instant::now();
    while since.elapsed() < Duration::from_millis(200) {
        assert_eq!(play(&plugin, 64, Input::default()).0[0], [1.0; 64]);
        std::thread::sleep(Duration::from_millis(5));
    }
    plugin.stop();
    plugin.start(48_000.0, 64);
    until(&plugin, |sound| sound[0] == [0.5; 64]);
}
