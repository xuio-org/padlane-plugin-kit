//! The timeline script: what the DAW and the player do, at exact beats.
//!
//! ```json
//! {
//!   "bpm": 120,
//!   "timeSignature": [4, 4],
//!   "beats": 16,
//!   "playing": true,
//!   "splitAtTransport": true,
//!   "steps": [
//!     {"at": 0,   "do": "param", "name": "Depth", "value": 0.5},
//!     {"at": 1,   "do": "param", "name": "Rate", "plain": 4.0},
//!     {"at": 2,   "do": "trigger", "name": "roll"},
//!     {"at": 3.5, "do": "hold", "name": "fill", "for": 0.75},
//!     {"at": 4,   "do": "tempo", "bpm": 140},
//!     {"at": 5,   "do": "loop", "from": 4, "to": 8},
//!     {"at": 10,  "do": "loop", "off": true},
//!     {"at": 11,  "do": "seek", "to": 2},
//!     {"at": 12,  "do": "stop"},
//!     {"at": 13,  "do": "play"},
//!     {"at": 14,  "do": "note", "pitch": 60, "velocity": 0.8, "for": 0.5}
//!   ]
//! }
//! ```
//!
//! - `at` counts the beats since the start of the script, at the tempo of that moment. It runs on while the
//!   transport is stopped, and a seek or a loop doesn't change it. So every step has one clear moment.
//! - `beats` is the length. Without it, the script is as long as the input sound.
//! - `value` is normalized (0 to 1), `plain` is the real value.
//! - `trigger` sets the parameter to 1, and to 0 again after 10 ms. `hold` keeps it at 1 for `for` beats.
//! - A step lands on its exact sample, also in the middle of a block.
//! - `splitAtTransport` (default `true`): a block ends early where tempo, position, loop or play state change,
//!   so that the plugin hears of it on the exact sample. With `false` the plugin hears of it at the next block,
//!   as in DAWs that don't split; then results depend on the block size by nature.

use serde_json::{Map, Value};
use vst3::Steinberg::Vst::{ProcessContext, ProcessContext_::StatesAndFlags_ as Flags};

use crate::{err, Instance, Result};

/// A timeline script. The module's text describes the JSON form.
#[derive(Debug, Clone, PartialEq)]
pub struct Script {
    /// Tempo at the start.
    pub bpm: f64,
    /// For example (4, 4).
    pub time_signature: (i32, i32),
    /// Length in beats.
    pub beats: Option<f64>,
    /// True if the transport runs from the start.
    pub playing: bool,
    /// True if blocks end early where the transport changes.
    pub split: bool,
    /// What happens, in any order.
    pub steps: Vec<Step>,
}

impl Default for Script {
    fn default() -> Self {
        Script { bpm: 120.0, time_signature: (4, 4), beats: None, playing: true, split: true, steps: Vec::new() }
    }
}

/// One line of a script.
#[derive(Debug, Clone, PartialEq)]
pub struct Step {
    /// Beats since the start of the script.
    pub at: f64,
    /// What happens then.
    pub action: Action,
}

/// What can happen in a script.
#[derive(Debug, Clone, PartialEq)]
pub enum Action {
    /// The transport starts, at the position where it stands.
    Play,
    /// The transport stops.
    Stop,
    /// A new tempo.
    Tempo(f64),
    /// Jump to this beat of the song.
    Seek(f64),
    /// Loop between two beats of the song.
    Loop(f64, f64),
    /// No loop any more.
    LoopOff,
    /// A parameter gets a normalized value.
    Param(String, f64),
    /// A parameter gets a real value.
    Plain(String, f64),
    /// A short press.
    Trigger(String),
    /// Held for this many beats.
    Hold(String, f64),
    /// A note: pitch, velocity, length in beats.
    Note(i16, f32, f64),
}

impl Script {
    /// Reads the JSON form. Unknown keys are errors, so that a typing mistake can't go unnoticed.
    pub fn parse(json: &str) -> Result<Script> {
        let v: Value = serde_json::from_str(json).map_err(|e| err(format!("The script is no valid JSON: {e}.")))?;
        let top = v.as_object().ok_or_else(|| err("The script must be a JSON object."))?;
        known("The script", top, &["bpm", "timeSignature", "beats", "playing", "splitAtTransport", "steps"])?;
        let mut s = Script::default();
        if top.contains_key("bpm") {
            s.bpm = tempo("The script", top)?;
        }
        if top.contains_key("beats") {
            s.beats = Some(number("The script", top, "beats")?).filter(|b| *b > 0.0);
            s.beats.ok_or_else(|| err("The script: \"beats\" must be above 0."))?;
        }
        if let Some(t) = top.get("timeSignature") {
            let part = |i: usize| t.get(i).and_then(Value::as_i64).filter(|n| (1..=64).contains(n)).map(|n| n as i32);
            s.time_signature = part(0).zip(part(1)).ok_or_else(|| err("The script: \"timeSignature\" must look like [4, 4]."))?;
        }
        for (key, to) in [("playing", &mut s.playing), ("splitAtTransport", &mut s.split)] {
            if let Some(b) = top.get(key) {
                *to = b.as_bool().ok_or_else(|| err(format!("The script: \"{key}\" must be true or false.")))?;
            }
        }
        let steps = top.get("steps").map_or(Some(&[][..]), |s| s.as_array().map(Vec::as_slice));
        for (i, step) in steps.ok_or_else(|| err("The script: \"steps\" must be a list."))?.iter().enumerate() {
            s.steps.push(parse_step(&format!("Step {}", i + 1), step)?);
        }
        Ok(s)
    }

    /// Reads a script file.
    pub fn read(path: impl AsRef<std::path::Path>) -> Result<Script> {
        let path = path.as_ref();
        let text = std::fs::read_to_string(path).map_err(|e| err(format!("Can't read {}: {e}.", path.display())))?;
        Script::parse(&text).map_err(|e| err(format!("{}: {e}", path.display())))
    }

    /// The sample at which a beat of the script falls.
    pub fn sample_at(&self, beat: f64, sample_rate: f64) -> u64 {
        let mut tempi: Vec<(f64, f64)> =
            self.steps.iter().filter_map(|s| if let Action::Tempo(b) = s.action { Some((s.at, b)) } else { None }).collect();
        tempi.sort_by(|a, b| a.0.total_cmp(&b.0));
        let (mut seconds, mut from, mut bpm) = (0.0, 0.0, self.bpm);
        for (at, next) in tempi.into_iter().take_while(|t| t.0 < beat) {
            seconds += (at - from) * 60.0 / bpm;
            (from, bpm) = (at, next);
        }
        seconds += (beat - from) * 60.0 / bpm;
        (seconds * sample_rate).round() as u64
    }

    /// Turns the steps into events on exact samples, in order of time.
    pub(crate) fn timeline(&self, plugin: &Instance, sample_rate: f64) -> Result<Vec<(u64, Event)>> {
        let mut all = Vec::new();
        for s in &self.steps {
            let at = self.sample_at(s.at, sample_rate);
            let end = |beats: f64| self.sample_at(s.at + beats, sample_rate).max(at + 1);
            match &s.action {
                Action::Param(n, v) => all.push((at, Event::Param(plugin.param(n)?.id, *v))),
                Action::Plain(n, v) => {
                    let id = plugin.param(n)?.id;
                    all.push((at, Event::Param(id, plugin.normalized(id, *v))));
                }
                Action::Trigger(n) => {
                    let id = plugin.param(n)?.id;
                    all.push((at, Event::Param(id, 1.0)));
                    all.push((at + (sample_rate * 0.01) as u64, Event::Param(id, 0.0)));
                }
                Action::Hold(n, beats) => {
                    let id = plugin.param(n)?.id;
                    all.push((at, Event::Param(id, 1.0)));
                    all.push((end(*beats), Event::Param(id, 0.0)));
                }
                Action::Note(pitch, velocity, beats) => {
                    all.push((at, Event::Note { pitch: *pitch, velocity: *velocity, on: true }));
                    all.push((end(*beats), Event::Note { pitch: *pitch, velocity: 0.0, on: false }));
                }
                other => all.push((at, Event::Transport(other.clone()))),
            }
        }
        // On the same sample an end comes before a new beginning, so that holds and notes in a row work.
        all.sort_by_key(|(at, e)| (*at, !matches!(e, Event::Param(_, 0.0) | Event::Note { on: false, .. })));
        Ok(all)
    }
}

/// An event on an exact sample.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Event {
    Transport(Action),
    Param(u32, f64),
    Note { pitch: i16, velocity: f32, on: bool },
}

fn known(who: &str, o: &Map<String, Value>, keys: &[&str]) -> Result<()> {
    match o.keys().find(|k| !keys.contains(&k.as_str())) {
        Some(k) => Err(err(format!("{who}: \"{k}\" is unknown here. Possible: {}.", keys.join(", ")))),
        None => Ok(()),
    }
}

fn number(who: &str, o: &Map<String, Value>, key: &str) -> Result<f64> {
    o.get(key).and_then(Value::as_f64).ok_or_else(|| err(format!("{who}: \"{key}\" must be a number.")))
}

fn tempo(who: &str, o: &Map<String, Value>) -> Result<f64> {
    let bpm = number(who, o, "bpm")?;
    if !(1.0..=2000.0).contains(&bpm) {
        return Err(err(format!("{who}: \"bpm\" must be between 1 and 2000.")));
    }
    Ok(bpm)
}

fn parse_step(who: &str, v: &Value) -> Result<Step> {
    let o = v.as_object().ok_or_else(|| err(format!("{who} must be a JSON object.")))?;
    let what = o.get("do").and_then(Value::as_str).unwrap_or("");
    let who = &format!("{who} ({what})");
    let keys = |more: &[&str]| known(who, o, &[&["at", "do"], more].concat());
    let num = |key: &str| number(who, o, key);
    let name = || o.get("name").and_then(Value::as_str).map(str::to_string).ok_or_else(|| err(format!("{who}: \"name\" is missing.")));
    let length = || num("for").and_then(|b| if b > 0.0 { Ok(b) } else { Err(err(format!("{who}: \"for\" must be above 0."))) });
    let at = num("at")?;
    if at < 0.0 {
        return Err(err(format!("{who}: \"at\" must not be negative.")));
    }
    let action = match what {
        "play" => keys(&[]).map(|_| Action::Play)?,
        "stop" => keys(&[]).map(|_| Action::Stop)?,
        "tempo" => {
            keys(&["bpm"])?;
            Action::Tempo(tempo(who, o)?)
        }
        "seek" => {
            keys(&["to"])?;
            Action::Seek(num("to")?)
        }
        "loop" if o.get("off") == Some(&Value::Bool(true)) => keys(&["off"]).map(|_| Action::LoopOff)?,
        "loop" => {
            keys(&["from", "to"])?;
            let (from, to) = (num("from")?, num("to")?);
            if to - from < 1.0 / 64.0 {
                return Err(err(format!("{who}: \"to\" must be at least 1/64 beat after \"from\".")));
            }
            Action::Loop(from, to)
        }
        "param" if o.contains_key("plain") => {
            keys(&["name", "plain"])?;
            Action::Plain(name()?, num("plain")?)
        }
        "param" => {
            keys(&["name", "value"])?;
            let v = num("value")?;
            if !(0.0..=1.0).contains(&v) {
                return Err(err(format!("{who}: \"value\" goes from 0 to 1; use \"plain\" for the real value.")));
            }
            Action::Param(name()?, v)
        }
        "trigger" => keys(&["name"]).and_then(|_| name()).map(Action::Trigger)?,
        "hold" => {
            keys(&["name", "for"])?;
            Action::Hold(name()?, length()?)
        }
        "note" => {
            keys(&["pitch", "velocity", "for"])?;
            let velocity = if o.contains_key("velocity") { num("velocity")? } else { 0.8 };
            Action::Note(num("pitch")?.clamp(0.0, 127.0) as i16, velocity.clamp(0.0, 1.0) as f32, length()?)
        }
        _ => {
            return Err(err(format!("{who}: \"do\" must be play, stop, tempo, seek, loop, param, trigger, hold or note.")));
        }
    };
    Ok(Step { at, action })
}

/// The song position of a DAW, exact for every sample and independent of the block size.
#[derive(Debug, Clone)]
pub struct Transport {
    sample_rate: f64,
    time_signature: (i32, i32),
    playing: bool,
    bpm: f64,
    cycle: Option<(f64, f64)>,
    /// At this sample the song was at this beat; everything else is counted from here, so that no error adds up.
    anchor: (u64, f64),
}

impl Transport {
    /// Stands at beat 0 of the song.
    pub fn new(script: &Script, sample_rate: f64) -> Self {
        Transport { sample_rate, time_signature: script.time_signature, playing: script.playing, bpm: script.bpm, cycle: None, anchor: (0, 0.0) }
    }

    fn per_sample(&self) -> f64 {
        self.bpm / 60.0 / self.sample_rate
    }

    /// The beat of the song at a sample that isn't before the last change.
    pub fn beat(&self, sample: u64) -> f64 {
        self.anchor.1 + if self.playing { (sample - self.anchor.0) as f64 * self.per_sample() } else { 0.0 }
    }

    /// The first sample after the loop's end, if the song is on its way there.
    pub fn wrap(&self) -> Option<u64> {
        let (_, end) = self.cycle.filter(|c| self.playing && self.anchor.1 < c.1)?;
        // The small constant keeps rounding errors from moving an exact end by a sample.
        let n = ((end - self.anchor.1) / self.per_sample() - 1e-6).ceil().max(1.0);
        Some(self.anchor.0 + n as u64)
    }

    /// Goes on to this sample, through as many loop ends as lie before it.
    pub fn advance(&mut self, sample: u64) {
        while let (Some(at), Some((from, to))) = (self.wrap().filter(|w| *w <= sample), self.cycle) {
            self.anchor = (at, from + (self.beat(at) - to).max(0.0));
        }
    }

    /// Something happens to the transport at this sample.
    pub fn apply(&mut self, action: &Action, sample: u64) {
        self.advance(sample);
        self.anchor = (sample, self.beat(sample));
        match action {
            Action::Play => self.playing = true,
            Action::Stop => self.playing = false,
            Action::Tempo(bpm) => self.bpm = *bpm,
            Action::Seek(to) => self.anchor.1 = *to,
            Action::Loop(from, to) => self.cycle = Some((*from, *to)),
            Action::LoopOff => self.cycle = None,
            _ => {}
        }
    }

    /// What the plugin gets to see for a block that begins at this sample.
    pub fn context(&self, sample: u64) -> ProcessContext {
        let beat = self.beat(sample);
        let (num, den) = self.time_signature;
        let bar = num as f64 * 4.0 / den as f64;
        let mut state = Flags::kTempoValid | Flags::kProjectTimeMusicValid | Flags::kBarPositionValid | Flags::kTimeSigValid | Flags::kContTimeValid;
        if self.playing {
            state |= Flags::kPlaying;
        }
        // SAFETY: zeros are valid for this plain struct.
        let mut c: ProcessContext = unsafe { std::mem::zeroed() };
        if let Some((from, to)) = self.cycle {
            state |= Flags::kCycleActive | Flags::kCycleValid;
            (c.cycleStartMusic, c.cycleEndMusic) = (from, to);
        }
        c.state = state as _;
        c.sampleRate = self.sample_rate;
        c.projectTimeSamples = (beat * 60.0 / self.bpm * self.sample_rate).round() as i64;
        c.continousTimeSamples = sample as i64;
        c.projectTimeMusic = beat;
        c.barPositionMusic = (beat / bar).floor() * bar;
        c.tempo = self.bpm;
        (c.timeSigNumerator, c.timeSigDenominator) = (num, den);
        c
    }
}
