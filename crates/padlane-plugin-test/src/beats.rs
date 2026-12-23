//! The part `beats` of the stage test: what Padlane sends ahead for a position of the song acts on that sample.
//!
//! The song is worked out sample by sample here, and the plugin only hears of it once per block, as in a DAW.
use padlane_link::transcript::FakeHost;
use padlane_model::{param_id, Manifest, Type};
use serde_json::{json, Value};

use crate::stage::{ask, hello, say, setup, welcome};
use crate::{err, onsets, Action, Audio, Block, Instance, Result, Script, Transport};

const RATE: f64 = 48000.0;
pub(crate) const SIZES: [usize; 3] = [64, 128, 512];
/// When a request is sent, and for which position. The tempo changes at 1.5, and the loop from 4 to 6 comes round
/// twice: 6 is its start and 6.6 is 0.6 after that.
const PLAN: [(f64, f64); 8] = [(0.2, 0.5), (0.7, 1.0), (1.3, 1.77), (1.9, 2.9), (2.0, 2.901), (3.5, 3.99), (5.8, 6.0), (5.9, 6.6)];
const LENGTH: f64 = 8.5;

/// How the song goes on, for one block size.
struct Song {
    /// Per block: the first sample, and what the plugin hears.
    blocks: Vec<(u64, vst3::Steinberg::Vst::ProcessContext)>,
    /// Per line of the plan: the block before which it is sent, and the sample where it has to act.
    plan: Vec<(usize, u64)>,
}

fn song(size: usize) -> Song {
    let mut t = Transport::new(&Script { bpm: 120.0, ..Script::default() }, RATE);
    let mut changes = vec![(1.5, Action::Tempo(174.3)), (3.0, Action::Loop(4.0, 6.0))].into_iter().peekable();
    let (mut blocks, mut plan) = (Vec::new(), vec![(None, None); PLAN.len()]);
    // The beats since the start, where the loop doesn't jump back.
    let (mut at, mut run, mut before) = (0u64, 0.0, 0.0);
    while run < LENGTH {
        t.advance(at);
        // A DAW tells of a change with the next block.
        while let Some((_, action)) = changes.next_if(|(beat, _)| *beat <= run) {
            t.apply(&action, at);
        }
        blocks.push((at, t.context(at)));
        for (line, (send, _)) in plan.iter_mut().zip(PLAN) {
            if line.0.is_none() && send <= run {
                line.0 = Some(blocks.len() - 1);
            }
        }
        let mut now = t.clone();
        for s in at..at + size as u64 {
            now.advance(s);
            let beat = now.beat(s);
            run += if beat < before { beat - before + 2.0 } else { beat - before };
            before = beat;
            for (line, (_, beat)) in plan.iter_mut().zip(PLAN) {
                // The small constant hides rounding.
                if line.1.is_none() && run >= beat - 1e-7 {
                    line.1 = Some(s);
                }
            }
        }
        at += size as u64;
    }
    Song { blocks, plan: plan.into_iter().filter_map(|(a, b)| a.zip(b)).collect() }
}

/// What a plugin has that can be sent for a beat.
pub(crate) struct Targets {
    /// A value that Live hears of: name, id of the parameter, two values that differ, and where the knob is then.
    value: Option<(String, u32, [Value; 2])>,
    /// A trigger that Live can press too, for comparison.
    trigger: Option<(String, u32)>,
}

impl Targets {
    pub fn of(manifest: &Manifest) -> Targets {
        let value = manifest.values.iter().filter(|(_, v)| v.automate).find_map(|(name, v)| {
            let two = match &v.ty {
                Type::Bool => [json!(false), json!(true)],
                Type::Choice { options } if options.len() > 1 => [json!(options[0]), json!(options[1])],
                Type::Int(r) | Type::Number(r) => [json!(r.min?), json!(r.max?)],
                _ => return None,
            };
            Some((name.clone(), param_id(name), two))
        });
        let trigger = manifest.triggers.iter().find(|(_, t)| t.automate).map(|(name, _)| (name.clone(), param_id(name)));
        Targets { value, trigger }
    }
}

/// Asks a plugin that is switched on what it has. `None` if it knows no link or no beats; why is said.
pub(crate) fn meet(host: &mut FakeHost) -> Result<Option<Targets>> {
    let Some(hello) = hello(host)? else {
        say("fact", "Never connects to Padlane Host");
        return Ok(None);
    };
    if !hello["caps"].as_array().is_some_and(|c| c.contains(&json!("beat-1"))) {
        say("fact", "Doesn't take a beat. Padlane then sends at the beat instead of ahead of it");
        return Ok(None);
    }
    let answer = ask(host, json!({"op": "manifest", "id": 1, "instance": hello["instance"]}))?;
    let manifest = Manifest::from_json(&answer["manifest"].to_string()).map_err(|e| err(format!("The manifest can't be read: {e:?}.")))?;
    Ok(Some(Targets::of(&manifest)))
}

/// Which of the two ways a trigger is pressed.
#[derive(Clone, Copy, PartialEq)]
enum By {
    Link,
    Live,
}

/// Plays the song once. Gives the sound and where the value reached Live.
fn play(p: &mut Instance, host: &mut FakeHost, song: &Song, size: usize, targets: &Targets, by: By) -> Result<(Audio, Vec<u64>)> {
    // That may switch the plugin off and on again, and then it says hello again.
    p.deactivate();
    p.activate(&setup(RATE, size))?;
    let hello = hello(host)?.ok_or_else(|| err("Switched off and on again, the plugin didn't connect."))?;
    let who = &hello["instance"];
    welcome(host, who)?;
    let mut sound = Audio { sample_rate: RATE, channels: vec![Vec::new(); p.channels().1] };
    let mut told = Vec::new();
    for (n, (at, context)) in song.blocks.iter().enumerate() {
        for (i, (_, (_, beat))) in song.plan.iter().zip(PLAN).enumerate().filter(|(_, ((block, _), _))| *block == n && by == By::Link) {
            let id = 10 + 2 * i as u64;
            // An answer that isn't "ok" is a problem, whatever the request was.
            let mut send = |mut msg: Value, id: u64| {
                (msg["id"], msg["instance"], msg["beat"]) = (json!(id), who.clone(), json!(beat));
                let answer = ask(host, msg)?;
                if answer["ev"] == "ok" { Ok(()) } else { Err(err(format!("A request for beat {beat} was refused: {}", answer["msg"]))) }
            };
            if let Some((name, _, two)) = &targets.value {
                send(json!({"op": "set", "values": {name: two[(i + 1) % 2]}}), id)?;
            }
            if let Some((name, _)) = &targets.trigger {
                send(json!({"op": "trigger", "name": name}), id + 1)?;
            }
        }
        let mut params = Vec::new();
        if let (By::Live, Some((_, id))) = (by, &targets.trigger) {
            for (_, s) in song.plan.iter().filter(|(_, s)| (*at..at + size as u64).contains(s)) {
                let offset = (s - at) as usize;
                params.extend([(*id, offset, 1.0), (*id, (offset + 1).min(size - 1), 0.0)]);
            }
        }
        p.process(&Block { frames: size, params: &params, context: Some(*context), ..Block::default() })?;
        if let Some((_, id, _)) = &targets.value {
            told.extend(p.told(*id).into_iter().map(|(offset, _)| at + offset as u64));
        }
        for (c, all) in sound.channels.iter_mut().enumerate() {
            all.extend_from_slice(p.output(c));
        }
    }
    Ok((sound, told))
}

/// The whole test for one block size.
pub(crate) fn check(p: &mut Instance, host: &mut FakeHost, targets: &Targets, size: usize) -> Result<()> {
    let song = song(size);
    let wanted: Vec<u64> = song.plan.iter().map(|p| p.1).collect();
    if wanted.len() != PLAN.len() {
        return Err(err("The test itself is wrong: a line of the plan never comes."));
    }
    let (sound, told) = play(p, host, &song, size, targets, By::Link)?;
    if let Some((name, ..)) = &targets.value {
        same(&format!("\"{name}\""), &wanted, &told).map_err(|e| err(format!("Blocks of {size}: {e}")))?;
        say("fact", &format!("Blocks of {size}: {} changes of \"{name}\", each on its sample", told.len()));
    }
    if let Some((name, _)) = &targets.trigger {
        let (reference, _) = play(p, host, &song, size, targets, By::Live)?;
        let (hits, live) = (onsets(&sound), onsets(&reference));
        if live.is_empty() && hits.is_empty() {
            say("fact", &format!("Blocks of {size}: \"{name}\" makes no sound of its own, so only that it is accepted was tested"));
        } else {
            let samples = |v: Vec<usize>| v.into_iter().map(|s| s as u64).collect::<Vec<_>>();
            let (hits, live) = (samples(hits), samples(live));
            same(&format!("the sound of \"{name}\""), &live, &hits).map_err(|e| err(format!("Blocks of {size}: {e}")))?;
            say("fact", &format!("Blocks of {size}: {} hits of \"{name}\", where Live's automation puts them", hits.len()));
        }
    }
    Ok(())
}

/// Every one on its sample, none missing and none too many.
fn same(what: &str, wanted: &[u64], got: &[u64]) -> Result<()> {
    if let Some((i, (w, g))) = wanted.iter().zip(got).enumerate().find(|(_, (w, g))| w != g) {
        return Err(err(format!("Number {} of {what} came at sample {g} instead of {w}.", i + 1)));
    }
    if wanted.len() != got.len() {
        return Err(err(format!("{what} came {} times instead of {}.", got.len(), wanted.len())));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_song_is_right_and_a_miss_is_told() {
        for size in SIZES {
            let s = song(size);
            let samples: Vec<u64> = s.plan.iter().map(|p| p.1).collect();
            assert_eq!(samples[..2], [12_000, 24_000], "0.5 and 1 beat at 120 bpm");
            // The new tempo counts from the first block after beat 1.5.
            let change = 36_000u64.next_multiple_of(size as u64);
            let after = |beat: f64| change as f64 + (beat - change as f64 / 24_000.0) * 60.0 / 174.3 * RATE;
            for (i, (_, beat)) in PLAN.iter().enumerate().skip(2) {
                // The jump of the loop is on a whole sample, so afterwards the song is up to one sample late.
                assert!((0.0..2.0).contains(&(samples[i] as f64 - after(*beat) + 1e-2)), "{beat}: {} {}", samples[i], after(*beat));
            }
        }
        assert!(same("x", &[1, 2], &[1, 2]).is_ok());
        assert_eq!(same("x", &[1, 2], &[1, 3]).unwrap_err().0, "Number 2 of x came at sample 3 instead of 2.");
        assert_eq!(same("x", &[1, 2], &[1]).unwrap_err().0, "x came 1 times instead of 2.");
    }
}
