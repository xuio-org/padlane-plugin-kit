//! Offline rendering: sound and a script in, sound out, faster than real time.

use std::time::{Duration, Instant as Clock};

use crate::script::Event;
use crate::{compare_onsets, err, null_test, onsets, Audio, Block, Host, Instance, Note, Result, Script, Setup, State, Transport};

/// How to render. Take the defaults and change what matters: `Render { block: 64, ..Render::default() }`.
#[derive(Debug, Clone, PartialEq)]
pub struct Render {
    /// The plugin in the bundle; `None` = the first one.
    pub class: Option<String>,
    /// Samples per second; `None` = as the input, or 48000. The input is converted if needed.
    pub sample_rate: Option<f64>,
    /// Samples per block.
    pub block: usize,
    /// Tells the plugin that this is an export. With `false` it believes that it plays live.
    pub offline: bool,
    /// What happens on the way; `None` = plays at 120 BPM.
    pub script: Option<Script>,
    /// Seconds to go on after the end.
    pub tail: f64,
    /// Cuts the plugin's latency from the start of the result.
    pub compensate: bool,
    /// Loaded before the start.
    pub state: Option<State>,
}

impl Default for Render {
    fn default() -> Self {
        Render { class: None, sample_rate: None, block: 128, offline: true, script: None, tail: 0.0, compensate: false, state: None }
    }
}

/// The result of a render.
#[derive(Debug, Clone)]
pub struct Rendered {
    /// What the plugin played.
    pub audio: Audio,
    /// The plugin's latency in samples.
    pub latency: u32,
    /// Computing time for the whole.
    pub took: Duration,
    /// The slowest block.
    pub slowest: Duration,
}

impl Host {
    /// Makes an instance, plays `input` and the script through it, and gives the result.
    pub fn render(&self, how: &Render, input: Option<&Audio>) -> Result<Rendered> {
        let mut plugin = self.instance_of(how.class.as_deref())?;
        if let Some(s) = &how.state {
            plugin.restore(s)?;
        }
        plugin.render(how, input)
    }
}

/// One block size of [`Host::compare_blocks`].
#[derive(Debug, Clone, PartialEq)]
pub struct Compared {
    /// Samples per block.
    pub block: usize,
    /// Hits that were found in the result.
    pub hits: usize,
    /// What was found, in a sentence.
    pub text: String,
    /// True if this result fits the first one.
    pub ok: bool,
}

impl Host {
    /// Renders the same thing once per block size and compares each result with the first one.
    ///
    /// Every hit has to be within `within` samples of the same hit in the first result. With `null`, the sound
    /// also has to be the same within that tolerance. The same size twice tests that two runs are equal.
    /// A result without any hit fails (unless `null` is used and there is sound), since it proves nothing.
    pub fn compare_blocks(&self, how: &Render, input: Option<&Audio>, blocks: &[usize], within: usize, null: Option<f32>) -> Result<Vec<Compared>> {
        let (mut all, mut first) = (Vec::new(), None::<(Audio, Vec<usize>)>);
        for &block in blocks {
            let audio = self.render(&Render { block, ..how.clone() }, input)?.audio;
            let found = onsets(&audio);
            let hits = found.len();
            let (reference, expected) = first.get_or_insert_with(|| (audio.clone(), found.clone()));
            let (mut ok, mut text) = match compare_onsets(expected, &found, within) {
                Ok(shift) => (true, format!("{hits} hits, moved by at most {shift} samples.")),
                Err(e) => (false, e),
            };
            if let Some(tolerance) = null {
                let n = null_test(reference, &audio, tolerance);
                ok &= n.passed();
                text = format!("{text} {n}");
            }
            if audio.first_not_finite().is_some() {
                (ok, text) = (false, "The result contains NaN or infinity.".into());
            } else if hits == 0 && (null.is_none() || audio.peak() == 0.0) {
                (ok, text) = (false, "No hit found in the result, so there is nothing to compare.".into());
            }
            all.push(Compared { block, hits, text, ok });
        }
        Ok(all)
    }
}

impl Instance {
    /// Like [`Host::render`], with an instance that exists already. `class` and `state` are not used.
    pub fn render(&mut self, how: &Render, input: Option<&Audio>) -> Result<Rendered> {
        if how.block == 0 {
            return Err(err("A block needs at least 1 sample."));
        }
        let rate = how.sample_rate.or(input.map(|a| a.sample_rate)).unwrap_or(48000.0);
        let input = input.map(|a| a.resampled(rate));
        let script = how.script.clone().unwrap_or_default();
        self.activate(&Setup { sample_rate: rate, max_block: how.block, offline: how.offline, strict: false })?;
        let latency = self.latency();
        let skip = if how.compensate { latency as usize } else { 0 };
        let body = match (script.beats, &input) {
            (Some(b), _) => script.sample_at(b, rate),
            (None, Some(a)) => a.frames() as u64,
            _ => return Err(err("How long? Give an input sound, or \"beats\" in the script.")),
        };
        let total = body + (how.tail * rate) as u64 + skip as u64;
        // Silence behind the end of the input, and a mono file on both sides.
        let input = input.map(|a| {
            let mut channels = a.channels;
            channels.iter_mut().for_each(|c| c.resize(total as usize, 0.0));
            if channels.len() == 1 {
                channels.push(channels[0].clone());
            }
            channels
        });
        let events = script.timeline(self, rate)?;
        let mut transport = Transport::new(&script, rate);
        let outs = self.channels().1;
        let mut out: Vec<Vec<f32>> = vec![Vec::with_capacity(total as usize); outs];
        // `next` = first event that hasn't happened; `heard` = the same for the transport alone.
        let (mut next, mut heard) = (0, 0);
        let (mut at, mut slowest, start) = (0u64, Duration::ZERO, Clock::now());
        let (mut params, mut notes, mut parts) = (Vec::new(), Vec::new(), Vec::<&[f32]>::new());
        while at < total {
            transport.advance(at);
            while let Some((_, e)) = events.get(heard).filter(|e| e.0 <= at) {
                if let Event::Transport(a) = e {
                    transport.apply(a, at);
                }
                heard += 1;
            }
            let mut end = (at / how.block as u64 + 1) * how.block as u64;
            if script.split {
                let change = events[heard..].iter().find(|(_, e)| matches!(e, Event::Transport(_))).map(|e| e.0);
                end = [change, transport.wrap()].into_iter().flatten().fold(end, u64::min);
            }
            end = end.min(total);
            params.clear();
            notes.clear();
            while let Some((s, e)) = events.get(next).filter(|e| e.0 < end) {
                let offset = (s - at) as usize;
                match e {
                    Event::Param(id, v) => {
                        self.show_value(*id, *v);
                        params.push((*id, offset, *v));
                    }
                    Event::Note { pitch, velocity, on } => notes.push(Note { offset, pitch: *pitch, velocity: *velocity, on: *on }),
                    Event::Transport(_) => {}
                }
                next += 1;
            }
            let frames = (end - at) as usize;
            parts.clear();
            parts.extend(input.iter().flatten().map(|c| &c[at as usize..end as usize]));
            let context = Some(transport.context(at));
            let took = self.process(&Block { frames, input: &parts, params: &params, notes: &notes, context });
            slowest = slowest.max(took.map_err(|e| err(format!("At sample {at}: {e}")))?);
            for (c, o) in out.iter_mut().enumerate() {
                o.extend_from_slice(self.output(c));
            }
            at = end;
        }
        self.deactivate();
        out.iter_mut().for_each(|c| drop(c.drain(..skip.min(c.len()))));
        Ok(Rendered { audio: Audio { sample_rate: rate, channels: out }, latency, took: start.elapsed(), slowest })
    }
}
