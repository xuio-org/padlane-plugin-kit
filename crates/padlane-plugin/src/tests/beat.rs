//! What is sent for a position of the song acts on its sample. The song is written down sample by sample here, so
//! that the test doesn't count like the code it tests.
use super::{block_at, start};
use crate::model::*;
use crate::vst::Shell;
use crate::{model, Audio, Context, Hold, Number, Plugin, Setup, Trigger};
use std::collections::BTreeMap;
use vst3::Steinberg::Vst::*;

const RATE: f64 = 48000.0;

/// Left: +1 for a hit, +10 for a press, +100 for letting go. Right: the value at each sample.
struct Ear(Trigger, Hold, Number);
impl Plugin for Ear {
    type Control = ();
    fn manifest() -> Manifest {
        let level = Type::number(0.0, 1.0).value();
        Manifest::new("org.example.ear", "Ear", "0.1.0", Class::Effect)
            .value("level", level.clone().automate())
            .value("other", level)
            .value("name", Type::text(8).value())
            .trigger("hit", Press::new().automate())
            .hold("grip", Press::new().automate())
    }
    fn new(setup: &Setup) -> (Self, ()) {
        (Ear(setup.trigger("hit"), setup.hold("grip"), setup.number("level")), ())
    }
    fn process(&mut self, audio: &mut Audio, ctx: &mut Context) {
        audio.left.fill(0.0);
        ctx.presses(&self.0).for_each(|s| audio.left[s] += 1.0);
        ctx.edges(&self.1).for_each(|e| audio.left[e.sample] += if e.on { 10.0 } else { 100.0 });
        audio.right.iter_mut().enumerate().for_each(|(i, s)| *s = ctx.at(&self.2, i) as f32);
    }
}

/// A song, one sample after the other.
struct Song {
    playing: bool,
    tempo: f64,
    beat: f64,
    cycle: Option<(f64, f64)>,
}

struct Room {
    shell: Shell<Ear>,
    song: Song,
    size: usize,
    /// Samples played so far.
    at: usize,
    /// Everything that happened: sample and sum.
    heard: Vec<(usize, f32)>,
    level: Vec<f32>,
    /// The position at every sample.
    beats: Vec<f64>,
}

impl Room {
    fn new(size: usize, max: usize) -> Self {
        let shell = Shell::<Ear>::new().unwrap();
        start(&shell, RATE, max as i32, false);
        let song = Song { playing: true, tempo: 120.0, beat: 0.0, cycle: None };
        Room { shell, song, size, at: 0, heard: vec![], level: vec![], beats: vec![] }
    }
    fn store(&self) -> &Store {
        &self.shell.instance.core.store
    }
    fn id(&self, name: &str) -> Id {
        self.store().id(name).unwrap()
    }
    fn hit(&self, beat: f64) {
        self.store().trigger_at(self.id("hit"), beat).unwrap();
    }
    fn grip(&self, by: &str, on: bool, beat: Option<f64>) {
        match beat {
            Some(beat) => self.store().hold_at(self.id("grip"), by, on, beat),
            None => self.store().hold(self.id("grip"), by, on),
        }
        .unwrap();
    }
    fn level(&self, v: f64, beat: f64) {
        self.store().set_many_at(&BTreeMap::from([("level".to_string(), Value::Number(v))]), beat).unwrap();
    }

    fn block(&mut self) {
        use ProcessContext_::StatesAndFlags_::*;
        let s = &mut self.song;
        let mut c: ProcessContext = unsafe { std::mem::zeroed() };
        let mut state = kTempoValid | kProjectTimeMusicValid;
        if s.playing {
            state |= kPlaying;
        }
        if let Some((from, to)) = s.cycle {
            state |= kCycleActive | kCycleValid;
            (c.cycleStartMusic, c.cycleEndMusic) = (from, to);
        }
        (c.state, c.tempo, c.projectTimeMusic) = (state, s.tempo, s.beat);
        let [left, right] = block_at(&self.shell, 0.0, self.size, Some(c));
        self.heard.extend(left.iter().enumerate().filter(|(_, v)| **v != 0.0).map(|(i, v)| (self.at + i, *v)));
        self.level.extend(right);
        for _ in 0..self.size {
            self.beats.push(s.beat);
            if s.playing {
                s.beat += s.tempo / 60.0 / RATE;
                if let Some((from, to)) = s.cycle.filter(|c| s.beat >= c.1 - 1e-9) {
                    s.beat += from - to;
                }
            }
        }
        self.at += self.size;
    }
    fn play(&mut self, seconds: f64) {
        (0..(seconds * RATE) as usize / self.size).for_each(|_| self.block());
    }
    /// The first sample from `since` on where the song is at `beat` or just past it.
    fn sample(&self, beat: f64, since: usize) -> usize {
        since + self.beats[since..].iter().position(|b| *b >= beat - 1e-7 && *b < beat + 0.01).unwrap()
    }
}

#[test]
fn every_kind_acts_on_its_sample() {
    // The last one: the host's block is longer than what the plugin gets at once.
    for (size, max) in [(64, 64), (128, 128), (512, 512), (333, 333), (512, 100)] {
        let mut r = Room::new(size, max);
        r.play(0.1);
        r.hit(0.7);
        r.hit(1.0);
        r.grip("a", true, Some(1.21));
        r.grip("a", false, Some(1.3));
        r.level(0.25, 1.1);
        r.level(0.75, 1.1001); // some samples later, usually in the same block
        assert_eq!(r.store().get(r.id("level")), 0.0, "not before it acts");
        let rev = r.store().rev();
        r.play(1.0);
        let at = |beat| r.sample(beat, 0);
        assert_eq!(r.heard, [(at(0.7), 1.0), (at(1.0), 1.0), (at(1.21), 10.0), (at(1.3), 100.0)], "blocks of {size}");
        let steps: Vec<_> = (1..r.level.len()).filter(|i| r.level[*i] != r.level[i - 1]).map(|i| (i, r.level[i])).collect();
        assert_eq!(steps, [(at(1.1), 0.25), (at(1.1001), 0.75)], "blocks of {size}");
        assert_eq!(r.store().rev(), rev + 4, "two values, one press, one release");
    }
}

#[test]
fn a_tempo_change_moves_what_waits() {
    for size in [64, 128, 512] {
        let mut r = Room::new(size, size);
        r.hit(2.0);
        r.play(0.3);
        r.song.tempo = 174.3;
        r.play(0.2);
        r.song.tempo = 60.0;
        r.play(2.0);
        assert_eq!(r.heard, [(r.sample(2.0, 0), 1.0)], "blocks of {size}");
    }
}

#[test]
fn a_loop_counts_on_from_its_start() {
    for size in [64, 128, 512] {
        let mut r = Room::new(size, size);
        r.song.cycle = Some((0.0, 1.01));
        r.play(0.4);
        [0.9, 1.01, 1.26].iter().for_each(|b| r.hit(*b));
        r.play(0.6);
        let jump = r.beats.windows(2).position(|b| b[1] < b[0]).unwrap() + 1;
        assert_eq!(r.heard, [(r.sample(0.9, 0), 1.0), (jump, 1.0), (r.sample(0.25, jump), 1.0)], "blocks of {size}");
        // Sent just before the jump, seen just after it: still this time round.
        r.heard.clear();
        let since = r.at;
        while r.song.beat < 0.95 {
            r.block();
        }
        while r.song.beat > 0.5 {
            r.block();
        }
        let back = r.at;
        r.hit(1.51);
        r.play(0.3);
        assert_eq!(r.heard, [(r.sample(0.5, back), 1.0)], "blocks of {size} since {since}");
    }
}

#[test]
fn passed_stopped_or_jumped_is_at_once() {
    let mut r = Room::new(128, 128);
    r.play(0.5);
    r.hit(0.2);
    let now = r.at;
    r.block();
    assert_eq!(r.heard, [(now, 1.0)], "passed");

    // Forward: what is still ahead goes on waiting.
    r.heard.clear();
    (r.hit(3.0), r.hit(8.0));
    r.block();
    r.song.beat = 7.9;
    let now = r.at;
    r.play(0.2);
    assert_eq!(r.heard, [(now, 1.0), (r.sample(8.0, now), 1.0)], "jumped over");

    r.heard.clear();
    r.hit(20.0);
    r.block();
    r.song.beat = 1.0;
    let now = r.at;
    r.block();
    assert_eq!(r.heard, [(now, 1.0)], "jumped back");

    // Sent just before the jump, seen just after it: at once too, not when the song gets there again.
    r.heard.clear();
    r.grip("a", true, None);
    r.block();
    r.song.beat = 64.0;
    r.block();
    r.heard.clear();
    r.grip("a", false, Some(64.25));
    r.song.beat = 1.0;
    let now = r.at;
    r.block();
    assert_eq!(r.heard, [(now, 100.0)], "jumped back before it was seen");

    r.heard.clear();
    r.hit(4.0);
    r.grip("a", true, Some(5.0));
    r.grip("a", false, Some(4.5));
    r.block();
    r.song.playing = false;
    let now = r.at;
    r.block();
    r.level(0.5, 400.0);
    r.block();
    assert_eq!(r.heard, [(now, 111.0)], "stopped: in the order sent, so first the press");
    assert_eq!(r.level[now + 128], 0.5);
}

#[test]
fn letting_go_and_leaving_drop_what_waits() {
    let mut r = Room::new(128, 128);
    r.play(0.1);
    // A finger that lifts before its press came.
    r.grip("a", true, Some(1.0));
    r.grip("a", false, None);
    r.play(0.5);
    assert_eq!(r.heard, []);
    // Held already, let go on the beat. Another finger isn't touched by it.
    r.grip("a", true, None);
    r.grip("b", true, Some(1.5));
    r.grip("a", false, Some(1.6));
    r.grip("b", false, Some(1.7));
    let now = r.at;
    r.play(0.5);
    assert_eq!(r.heard, [(now, 10.0), (r.sample(1.7, 0), 100.0)]);

    // The connection breaks: held is let go, waiting is dropped, and the places are free again.
    r.heard.clear();
    r.grip("a", true, Some(2.3));
    r.play(0.2);
    r.grip("a", false, Some(9.0));
    r.level(0.9, 9.0);
    (0..62).for_each(|_| r.hit(9.0));
    assert_eq!(r.store().trigger_at(r.id("hit"), 9.0).unwrap_err().code, Code::Busy);
    r.block();
    assert!(r.store().trigger_at(r.id("hit"), 9.0).is_err(), "also while the audio thread keeps them");
    r.store().release_all_remote();
    let now = r.at;
    r.block();
    assert_eq!(r.heard, [(r.sample(2.3, 0), 10.0), (now, 100.0)]);
    r.song.beat = 8.99;
    (0..64).for_each(|_| r.hit(9.0));
    r.heard.clear();
    r.play(0.1);
    assert_eq!(r.heard, [(r.sample(9.0, 0), 64.0)]);
    assert_eq!(r.store().get(r.id("level")), 0.0);
}

#[test]
fn nothing_acts_while_live_exports() {
    let mut r = Room::new(128, 128);
    (r.hit(0.1), r.grip("a", true, Some(0.1)));
    start(&r.shell, RATE, 128, true);
    r.hit(0.1); // on its way at that moment
    r.play(0.2);
    assert_eq!(r.heard, []);
}

#[test]
fn live_and_a_beat_in_one_block() {
    let mut r = Room::new(512, 512);
    let vst = |r: &Room, name: &str| r.shell.instance.core.params[r.shell.instance.core.param_of(r.id(name)).unwrap()].vst;
    let live = |r: &Room, name: &str, points: &[(usize, f64)]| {
        let id = vst(r, name);
        let mut side = crate::core::lock(&r.shell.instance.side);
        side.as_mut().unwrap().block.param(&r.shell.instance.core, id, points.iter().copied());
    };
    r.block();
    let beat = |sample: usize| (r.at + sample) as f64 * 120.0 / 60.0 / RATE;
    // Live holds from 10 to 50, a finger from 30 to 200: one press, one release.
    let (on, off, step) = (beat(30), beat(200), beat(100));
    r.grip("a", true, Some(on));
    r.grip("a", false, Some(off));
    r.level(0.5, step);
    live(&r, "grip", &[(10, 1.0), (50, 0.0)]);
    live(&r, "level", &[(0, 1.0), (300, 1.0)]);
    r.block();
    assert_eq!(r.heard, [(522, 10.0), (712, 100.0)]);
    assert_eq!((r.level[512 + 99], r.level[512 + 100], r.level[512 + 400]), (1.0, 0.5, 0.5));
}

#[test]
fn what_cannot_wait_is_refused_whole() {
    let r = Room::new(64, 64);
    let set = |values: &[(&str, Value)]| {
        let values = values.iter().map(|(n, v)| (n.to_string(), v.clone())).collect();
        r.store().set_many_at(&values, 1.0).map_err(|e| e.code)
    };
    assert_eq!(set(&[("level", 0.5.into()), ("name", "x".into())]), Err(Code::BadArgs));
    assert_eq!(set(&[("level", 7.0.into()), ("nope", 1.0.into())]), Err(Code::UnknownName));
    assert_eq!(r.shell.instance.core.store.take_timed(), None);
    let taken = set(&[("level", 7.0.into()), ("other", 0.5.into())]).unwrap();
    assert_eq!((taken.values["level"].clone(), taken.text["other"].as_str()), (model::Value::Number(1.0), "0.5"));
}
