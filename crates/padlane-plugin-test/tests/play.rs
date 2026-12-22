//! What the host plays: rendering, the timeline script, and the comparison of sounds.
//!
//! `Metronome` of the test plugin clicks on every beat of the song position that the host reports, and `Click`
//! on the sample at which it goes up. So the clicks show what the plugin was told, and when.

mod common;

use common::{host, with};
use padlane_plugin_test::{compare_onsets, null_test, onsets, Audio, Block, Edit, Render, Script, Setup, Signal};

fn script(json: &str) -> Option<Script> {
    Some(Script::parse(json).unwrap())
}

fn clicks(how: &Render) -> Vec<usize> {
    onsets(&host().render(how, None).unwrap().audio)
}

#[test]
fn one_changed_sample_is_found() {
    let a = Audio::signal(Signal::Noise, 48000.0, 4800);
    assert!(null_test(&a, &a, 0.0).passed());
    let mut b = a.clone();
    b.channels[1][1234] += 0.01;
    b.channels[0][4000] += 0.02;
    let n = null_test(&a, &b, 0.001);
    let (first, worst) = (n.first.unwrap(), n.worst.unwrap());
    assert_eq!((first.sample, first.channel, worst.sample, n.count), (1234, 1, 4000, 2));
    assert!(!n.passed() && null_test(&a, &b, 0.03).passed());
    assert!(n.to_string().contains("Different from sample 1234 on"), "{n}");
    b.channels.iter_mut().for_each(|c| c.truncate(4700));
    assert!(null_test(&a, &b, 1.0).to_string().contains("lengths differ"));
    b = a.clone();
    b.channels[0][7] = f32::NAN;
    assert_eq!(null_test(&a, &b, 1.0).first.unwrap().sample, 7, "NaN is a difference at any tolerance");
}

#[test]
fn onsets_of_clicks_and_drums() {
    let mut a = Audio::silence(48000.0, 48000);
    a.channels[0][1000] = 0.8;
    // A drum: a tone that begins at full level and dies away.
    for i in 0..9600 {
        a.channels[1][20000 + i] = (i as f32 * 0.02).cos() * (-(i as f32) / 2400.0).exp();
    }
    a.channels[0][40000] = -0.5;
    assert_eq!(onsets(&a), [1000, 20000, 40000]);
    assert!(onsets(&Audio::silence(48000.0, 4800)).is_empty());
    assert_eq!(compare_onsets(&[10, 20], &[10, 21], 1), Ok(1));
    assert!(compare_onsets(&[10, 20], &[10, 22], 1).unwrap_err().contains("Hit 2 is at sample 20 against 22"));
    assert!(compare_onsets(&[10, 20, 30], &[10, 30], 1).unwrap_err().contains("part at hit 2"));
}

/// 48 kHz: 24000 samples per beat at 120 BPM, 12000 at 240.
const TIMELINE: &str = r#"{"bpm": 120, "beats": 10, "steps": [
    {"at": 0,   "do": "param", "name": "Metronome", "value": 1},
    {"at": 2.5, "do": "tempo", "bpm": 240},
    {"at": 3.5, "do": "seek", "to": 6.75},
    {"at": 5,   "do": "stop"},
    {"at": 6,   "do": "play"},
    {"at": 7,   "do": "loop", "from": 9, "to": 9.5}
]}"#;

#[test]
fn tempo_seek_stop_and_loop_on_the_exact_sample() {
    // Beats 0, 1, 2 at 120 BPM | 3 at 240 BPM | seek at 72000 to 6.75: 7 and 8 | stop at 90000, play at 102000
    // from 8.25: 9 | loop from 114000 on, at 9.25: 9 again after half a beat of the song each time. The loop ends
    // between two beats, so a jump that comes a sample late has no click at all.
    let expected = [0, 24000, 48000, 66000, 75000, 87000, 111000, 117000, 123000, 129000, 135000, 141000, 147000];
    for block in [64, 128, 441, 512, 4096] {
        let how = Render { block, script: script(TIMELINE), ..with("Good") };
        assert_eq!(clicks(&how), expected, "blocks of {block}");
        assert_eq!(host().render(&how, None).unwrap().audio.frames(), 150000);
    }
    // Without the split the plugin hears of a change at the next block, so the hits move with the block size.
    let whole = TIMELINE.replacen('{', r#"{"splitAtTransport": false, "#, 1);
    let how = Render { block: 4096, script: script(&whole), ..with("Good") };
    assert_ne!(clicks(&how), expected);
}

#[test]
fn a_trigger_lands_in_the_middle_of_a_block() {
    let json = r#"{"beats": 4, "steps": [
        {"at": 1.01, "do": "trigger", "name": "Click"},
        {"at": 2.5,  "do": "hold", "name": "Click", "for": 0.5},
        {"at": 3.3,  "do": "trigger", "name": "Click"}]}"#;
    for (rate, expected) in [(48000.0, [24240, 60000, 79200]), (96000.0, [48480, 120000, 158400])] {
        for block in [64, 512, 4096] {
            let how = Render { block, sample_rate: Some(rate), script: script(json), ..with("Good") };
            assert_eq!(clicks(&how), expected, "blocks of {block} at {rate} Hz");
        }
    }
}

#[test]
fn mistakes_in_a_script_are_named() {
    for (json, words) in [
        (r#"{"beats": 1, "steps": [{"at": 0, "do": "jump"}]}"#, "jump"),
        (r#"{"beats": 1, "step": []}"#, "step"),
        (r#"{"beats": 1, "steps": [{"at": 0, "do": "loop", "from": 4, "to": 4}]}"#, "loop"),
        (r#"{"beats": 1, "bpm": 0}"#, "bpm"),
    ] {
        let e = Script::parse(json).unwrap_err().to_string();
        assert!(e.contains(words), "{json}: {e}");
    }
    let how = Render { script: script(r#"{"beats": 1, "steps": [{"at": 0, "do": "param", "name": "Gian", "value": 1}]}"#), ..with("Good") };
    let e = host().render(&how, None).unwrap_err().to_string();
    assert!(e.contains("Gian"), "{e}");
}

#[test]
fn latency_is_cut_from_the_start() {
    let sound = Audio::signal(Signal::Noise, 48000.0, 10000);
    let how = Render { compensate: true, ..with("Delayed") };
    let r = host().render(&how, Some(&sound)).unwrap();
    assert_eq!(r.latency, 32);
    assert!(null_test(&sound, &r.audio, 0.0).passed());
    let raw = host().render(&with("Delayed"), Some(&sound)).unwrap().audio;
    assert_eq!(raw.channels[0][32..], sound.channels[0][..10000 - 32]);
    // The end of the sound comes out as well when the render goes on long enough.
    let long = host().render(&Render { tail: 0.1, ..with("Delayed") }, Some(&sound)).unwrap().audio;
    assert_eq!((long.frames(), long.channels[1][10031]), (14800, sound.channels[1][9999]));
}

#[test]
fn a_controller_of_its_own_gets_and_sends_messages() {
    let host = host();
    let plugin = host.instance_of(Some("Halves")).unwrap();
    assert_eq!(plugin.latency(), 7, "the controller's message carries this number");
    assert_eq!(plugin.params().len(), 4);
}

#[test]
fn the_track_name_arrives() {
    let host = host();
    let mut plugin = host.instance_of(Some("Good")).unwrap();
    assert!(plugin.set_track("Bäss 🎸", 3, 0xff8800));
    let track = plugin.param("Track").unwrap().id;
    assert_eq!(plugin.text(track, 0.0), "Bäss 🎸");
}

#[test]
fn edits_of_the_plugin_come_back_with_the_next_block() {
    let host = host();
    let mut plugin = host.instance_of(Some("Good")).unwrap();
    plugin.activate(&Setup::default()).unwrap();
    plugin.show_value(3, 0.25); // the plugin answers by moving its gain
    assert_eq!(plugin.edits(), [Edit::Begin(0), Edit::Perform(0, 0.25), Edit::End(0)]);
    let one = [1.0f32; 128];
    plugin.process(&Block { frames: 128, input: &[&one, &one], ..Block::default() }).unwrap();
    assert_eq!(plugin.output(1), [0.25; 128]);
}

#[test]
fn a_saved_state_is_there_from_the_first_sample() {
    let host = host();
    let sound = Audio::signal(Signal::Noise, 48000.0, 1000);
    let plugin = host.instance_of(Some("Good")).unwrap();
    plugin.show_value(0, 0.5);
    let state = Some(plugin.save().unwrap());
    let half = host.render(&Render { state, ..with("Good") }, Some(&sound)).unwrap().audio;
    assert_eq!(half.channels[0][0], sound.channels[0][0] * 0.5);
}

#[test]
fn a_wav_file_loses_nothing() {
    let path = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join("round.wav");
    let sound = Audio::signal(Signal::Noise, 44100.0, 5000);
    sound.write(&path).unwrap();
    assert_eq!(Audio::read(&path).unwrap(), sound);
}

#[test]
fn another_sample_rate_keeps_the_sound() {
    let tone = |rate: f64, hz: f64| {
        let wave: Vec<f32> = (0..rate as usize).map(|i| (i as f64 / rate * hz * std::f64::consts::TAU).sin() as f32 * 0.5).collect();
        Audio { sample_rate: rate, channels: vec![wave.clone(), wave] }
    };
    // The ends are left out: there the filter reaches into nothing.
    let middle = |a: &Audio| Audio { sample_rate: a.sample_rate, channels: a.channels.iter().map(|c| c[200..c.len() - 200].to_vec()).collect() };
    for (from, to) in [(48000.0, 44100.0), (44100.0, 96000.0)] {
        let n = null_test(&middle(&tone(from, 1000.0).resampled(to)), &middle(&tone(to, 1000.0)), 0.001);
        assert!(n.passed(), "{from} to {to}: {n}");
    }
    // 23 kHz doesn't fit into 44.1 kHz. It has to go, not come back as another tone.
    assert!(middle(&tone(48000.0, 23000.0).resampled(44100.0)).peak() < 0.01);
    let r = host().render(&Render { sample_rate: Some(96000.0), ..with("Good") }, Some(&tone(48000.0, 1000.0))).unwrap();
    assert_eq!((r.audio.sample_rate, r.audio.frames()), (96000.0, 96000));
}
