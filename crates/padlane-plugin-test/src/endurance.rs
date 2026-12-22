//! The endurance run: several instances in real time, for minutes or hours.
//!
//! It replaces neither the DAW nor the computer on the stage, but finds most problems before: blocks that take
//! too long, memory that grows, sound that breaks after a while.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::time::{Duration, Instant as Clock};

use serde_json::{json, Value};

use crate::{err, system, Audio, Block, Host, Instance, Note, Result, Script, Setup, Signal, Transport};

/// What to run.
#[derive(Debug, Clone, PartialEq)]
pub struct Endurance {
    /// The plugin in the bundle; `None` = the first one.
    pub class: Option<String>,
    /// Number of instances.
    pub instances: usize,
    /// Audio threads. The instances are shared out among them, as a DAW does with its tracks.
    pub threads: usize,
    /// Samples per block.
    pub block: usize,
    /// Samples per second.
    pub sample_rate: f64,
    /// How long.
    pub seconds: f64,
    /// So many blocks may miss their deadline.
    pub allow_late: u64,
    /// Memory may grow by so many megabytes between the second and the last quarter of the run.
    pub max_growth_mb: f64,
}

impl Default for Endurance {
    fn default() -> Self {
        Endurance { class: None, instances: 8, threads: 1, block: 128, sample_rate: 48000.0, seconds: 60.0, allow_late: 0, max_growth_mb: 2.0 }
    }
}

/// The state of things at one moment of the run.
#[derive(Debug, Clone, PartialEq)]
pub struct Moment {
    /// Seconds since the start.
    pub seconds: f64,
    /// CPU load since the last moment, in percent of one core.
    pub cpu: f64,
    /// Memory of the process in megabytes.
    pub memory_mb: f64,
    /// Slowest block so far, in microseconds, all instances of one thread together.
    pub slowest_us: f64,
    /// Blocks so far that took longer than they last.
    pub late: u64,
}

/// The result of [`run`].
#[derive(Debug, Clone, PartialEq)]
pub struct Endured {
    /// What was run.
    pub how: Endurance,
    /// Blocks per audio thread, all threads together.
    pub blocks: u64,
    /// How long one block lasts, in microseconds: the deadline.
    pub deadline_us: f64,
    /// Average computing time of a block, in microseconds.
    pub average_us: f64,
    /// CPU load of the whole process, in percent of one core.
    pub cpu: f64,
    /// Growth of the memory between the second and the last quarter, in megabytes.
    pub growth_mb: f64,
    /// Blocks for which the Mac woke the audio thread more than one block too late. Not the plugin's fault.
    pub woken_late: u64,
    /// Regular measurements; the last one is the end of the run.
    pub log: Vec<Moment>,
    /// What is wrong, in sentences. Empty = passed.
    pub problems: Vec<String>,
}

#[derive(Default)]
pub(crate) struct Shared {
    pub(crate) stop: AtomicBool,
    pub(crate) blocks: AtomicU64,
    pub(crate) busy_ns: AtomicU64,
    pub(crate) slowest_ns: AtomicU64,
    pub(crate) late: AtomicU64,
    pub(crate) woken_late: AtomicU64,
    pub(crate) broken: AtomicU64,
    pub(crate) failed: AtomicU64,
}

/// Runs the instances in real time. `each` gets a regular measurement, about 20 per run and at most one per minute.
pub fn run(host: &Host, how: &Endurance, mut each: impl FnMut(&Moment)) -> Result<Endured> {
    if how.instances == 0 || how.block == 0 || how.threads == 0 || how.seconds <= 0.0 {
        return Err(err("Instances, threads, block size and time must be above 0."));
    }
    let setup = Setup { sample_rate: how.sample_rate, max_block: how.block, offline: false, strict: false };
    let mut groups: Vec<Vec<Instance>> = (0..how.threads.min(how.instances)).map(|_| Vec::new()).collect();
    let count = groups.len();
    for i in 0..how.instances {
        let mut plugin = host.instance_of(how.class.as_deref())?;
        plugin.activate(&setup)?;
        groups[i % count].push(plugin);
    }
    let shared = Shared::default();
    let start = Clock::now();
    let cpu_start = system::usage().1;
    let (mut memory, mut log) = (Vec::<(f64, f64)>::new(), Vec::<Moment>::new());
    let every = (how.seconds / 20.0).clamp(0.25, 60.0);
    let groups = std::thread::scope(|s| {
        let running: Vec<_> = groups.into_iter().map(|g| s.spawn(|| play(g, (how.block, how.sample_rate), &Script::default(), &shared))).collect();
        let mut last = (0.0, cpu_start);
        loop {
            let wait = (how.seconds - start.elapsed().as_secs_f64()).clamp(0.0, (every / 4.0).min(1.0));
            std::thread::sleep(Duration::from_secs_f64(wait));
            let now = start.elapsed().as_secs_f64();
            let (bytes, cpu) = system::usage();
            memory.push((now, bytes as f64 / 1e6));
            let over = now >= how.seconds;
            if over || now - last.0 >= every {
                let m = Moment {
                    seconds: now,
                    cpu: (cpu - last.1) / (now - last.0) * 100.0,
                    memory_mb: bytes as f64 / 1e6,
                    slowest_us: shared.slowest_ns.load(Relaxed) as f64 / 1e3,
                    late: shared.late.load(Relaxed),
                };
                each(&m);
                log.push(m);
                last = (now, cpu);
            }
            if over {
                shared.stop.store(true, Relaxed);
                break;
            }
        }
        // The instances come back, so that they end on the thread that made them.
        running.into_iter().filter_map(|t| t.join().ok()).collect::<Vec<_>>()
    });
    let wall = start.elapsed().as_secs_f64();
    let cpu = (system::usage().1 - cpu_start) / wall * 100.0;
    drop(groups);
    let quarter = |a: f64, b: f64| median(memory.iter().filter(|m| (a..=b).contains(&(m.0 / how.seconds))).map(|m| m.1).collect());
    let growth_mb = quarter(0.75, 1.1) - quarter(0.25, 0.5);
    let get = |a: &AtomicU64| a.load(Relaxed);
    let (blocks, late, broken) = (get(&shared.blocks), get(&shared.late), get(&shared.broken));
    let deadline_us = how.block as f64 / how.sample_rate * 1e6;
    let slowest_us = get(&shared.slowest_ns) as f64 / 1e3;
    let mut problems = Vec::new();
    if late > how.allow_late {
        problems.push(format!("{late} of {blocks} blocks took longer than the {deadline_us:.0} us they last (allowed: {}). The slowest took {slowest_us:.0} us.", how.allow_late));
    }
    if growth_mb > how.max_growth_mb {
        problems.push(format!("Memory grew by {growth_mb:.1} MB between the second and the last quarter of the run (allowed: {} MB).", how.max_growth_mb));
    }
    if broken > 0 {
        problems.push(format!("{broken} blocks contained NaN or infinity."));
    }
    if get(&shared.failed) > 0 {
        problems.push(format!("process() answered with an error {} times.", get(&shared.failed)));
    }
    let wanted = how.seconds * how.sample_rate / how.block as f64 * count as f64;
    if (blocks as f64) < wanted * 0.9 {
        problems.push(format!("Only {blocks} of about {wanted:.0} blocks were played: the run couldn't keep up with real time."));
    }
    let average_us = get(&shared.busy_ns) as f64 / 1e3 / blocks.max(1) as f64;
    Ok(Endured { how: how.clone(), blocks, deadline_us, average_us, cpu, growth_mb, woken_late: get(&shared.woken_late), log, problems })
}

fn median(mut v: Vec<f64>) -> f64 {
    v.sort_by(f64::total_cmp);
    v.get(v.len() / 2).copied().unwrap_or(0.0)
}

/// One audio thread: all its instances, block after block, at the pace of real time.
pub(crate) fn play(mut plugins: Vec<Instance>, (block_size, rate): (usize, f64), script: &Script, shared: &Shared) -> Vec<Instance> {
    let period = Duration::from_secs_f64(block_size as f64 / rate);
    system::become_audio_thread(period.as_secs_f64());
    // One second of noise with a hit every quarter, over and over.
    let frames = (rate as usize / block_size).max(1) * block_size;
    let mut sound = Audio::signal(Signal::Noise, rate, frames);
    let quarter = (frames / 4).max(1);
    for ch in &mut sound.channels {
        ch.iter_mut().enumerate().for_each(|(i, x)| *x *= 1.0 - (i % quarter) as f32 / quarter as f32);
    }
    let transport = Transport::new(script, rate);
    let (mut at, mut next) = (0u64, Clock::now());
    while !shared.stop.load(Relaxed) {
        let from = at as usize % frames;
        let input = [&sound.channels[0][from..from + block_size], &sound.channels[1][from..from + block_size]];
        // Instruments get a short note at every hit.
        let key = |offset, on| Note { offset, pitch: 60, velocity: 0.8, on };
        let near = |p: usize| (p >= from && p < from + block_size).then(|| p - from);
        let hit = (0..4).find_map(|q| near(q * quarter)).map(|o| key(o, true));
        let lift = (0..4).find_map(|q| near(q * quarter + quarter / 2)).map(|o| key(o, false));
        let mut notes: Vec<Note> = hit.into_iter().chain(lift).collect();
        notes.sort_by_key(|n| n.offset);
        let block = Block { frames: block_size, input: &input, notes: &notes, context: Some(transport.context(at)), ..Block::default() };
        let mut busy = Duration::ZERO;
        let mut finite = true;
        for p in &mut plugins {
            match p.process(&block) {
                Ok(t) => busy += t,
                Err(_) => {
                    shared.failed.fetch_add(1, Relaxed);
                }
            }
            finite &= (0..p.channels().1).all(|c| p.output(c).iter().all(|x| x.is_finite()));
        }
        at += block_size as u64;
        // The first blocks fill caches and touch new memory; a DAW plays them before anyone listens.
        if at > 10 * block_size as u64 {
            shared.slowest_ns.fetch_max(busy.as_nanos() as u64, Relaxed);
            shared.late.fetch_add((busy > period) as u64, Relaxed);
        }
        shared.busy_ns.fetch_add(busy.as_nanos() as u64, Relaxed);
        shared.blocks.fetch_add(1, Relaxed);
        shared.broken.fetch_add(!finite as u64, Relaxed);
        next += period;
        match next.checked_duration_since(Clock::now()) {
            Some(wait) => {
                std::thread::sleep(wait);
                if next.elapsed() > period {
                    shared.woken_late.fetch_add(1, Relaxed);
                }
            }
            // Too late already: go on from here instead of rushing after the lost time.
            None => next = next.max(Clock::now() - period),
        }
    }
    plugins
}

impl Endured {
    /// True if nothing is wrong.
    pub fn passed(&self) -> bool {
        self.problems.is_empty()
    }

    /// Everything as JSON, for a log file.
    pub fn json(&self) -> Value {
        let round = |x: f64| (x * 100.0).round() / 100.0;
        let end = self.log.last();
        json!({
            "ok": self.passed(), "problems": self.problems,
            "instances": self.how.instances, "threads": self.how.threads, "block": self.how.block,
            "sampleRate": self.how.sample_rate, "seconds": self.how.seconds,
            "blocks": self.blocks, "deadlineUs": round(self.deadline_us), "averageUs": round(self.average_us),
            "slowestUs": round(end.map_or(0.0, |m| m.slowest_us)), "late": end.map_or(0, |m| m.late), "wokenLate": self.woken_late,
            "cpuPercent": round(self.cpu), "memoryMb": round(end.map_or(0.0, |m| m.memory_mb)), "growthMb": round(self.growth_mb),
            "log": self.log.iter().map(|m| json!({
                "seconds": round(m.seconds), "cpuPercent": round(m.cpu), "memoryMb": round(m.memory_mb),
                "slowestUs": round(m.slowest_us), "late": m.late,
            })).collect::<Vec<_>>(),
        })
    }
}

impl std::fmt::Display for Endured {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        let h = &self.how;
        let (slowest, late, memory) = self.log.last().map_or((0.0, 0, 0.0), |m| (m.slowest_us, m.late, m.memory_mb));
        writeln!(f, "{} instances on {} audio threads, {} samples at {} Hz, {:.0} s.", h.instances, h.threads, h.block, h.sample_rate, h.seconds)?;
        writeln!(f, "Blocks: {} played, {late} too slow. Average {:.1} us, slowest {slowest:.1} us, deadline {:.0} us.", self.blocks, self.average_us, self.deadline_us)?;
        write!(f, "CPU {:.1} % of one core. Memory {memory:.1} MB, grown by {:.2} MB.", self.cpu, self.growth_mb)?;
        if self.woken_late > 0 {
            write!(f, "\nThe Mac woke the audio thread late {} times. That is not the plugin, but the Mac is busy.", self.woken_late)?;
        }
        for p in &self.problems {
            write!(f, "\nFAILED: {p}")?;
        }
        Ok(())
    }
}
