//! The stage test: what a plugin must survive before it may go on a stage.
//!
//! Every part runs in a process of its own (the tool `plugin-test` starts itself again), so a crash or a hang of
//! the plugin becomes a line in the report. Parts run at the same time.

use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::Ordering::Relaxed;
use std::sync::Mutex;
use std::time::{Duration, Instant as Clock};

use padlane_link::transcript::FakeHost;
use serde_json::{json, Value};

use crate::endurance::{play, Shared};
use crate::{beats, err, system, Audio, Block, Edit, Host, Instance, Note, Random, Result, Script, Setup, Signal, Transport};

/// Block sizes that are tested one by one.
const SIZES: [usize; 24] =
    [1, 2, 3, 7, 16, 31, 32, 33, 64, 100, 127, 128, 255, 256, 441, 480, 512, 1000, 1023, 1024, 2048, 3001, 4095, 4096];
/// Marks the child's own lines, because a plugin may print too.
const MARK: &str = "@plugin-test ";

/// The parts: name for the command line, and what it proves.
pub const PARTS: [(&str, &str); 11] = [
    ("scan", "Scanning starts no thread and opens no connection"),
    ("reload", "Loads and unloads 50 times"),
    ("blocks-44100", "Block sizes 1 to 4096 at 44100 Hz"),
    ("blocks-48000", "Block sizes 1 to 4096 at 48000 Hz"),
    ("blocks-88200", "Block sizes 1 to 4096 at 88200 Hz"),
    ("blocks-96000", "Block sizes 1 to 4096 at 96000 Hz"),
    ("signals", "Silence, noise, denormals, NaN and infinity as input"),
    ("parameters", "Random parameters while playing"),
    ("state", "Saves its state and loads it again"),
    ("host", "Padlane Host appears and disappears while the plugin plays"),
    ("beats", "What Padlane sends ahead for a beat acts on its sample"),
];

/// How to test.
#[derive(Debug, Clone)]
pub struct Stage {
    /// The plugin in the bundle; `None` = the first one.
    pub class: Option<String>,
    /// Only these parts; empty = all.
    pub parts: Vec<String>,
    /// Notes count as problems too.
    pub strict: bool,
    /// Computing time that a block may take, as a part of its length. At least 1 ms is always allowed.
    pub limit: f64,
    /// Start of the random numbers. The same seed gives the same test.
    pub seed: u64,
    /// A part that runs longer is stopped and has failed.
    pub timeout: Duration,
    /// Parts that run at the same time.
    pub jobs: usize,
    /// The program `plugin-test`. In a plugin's own test: the path of the built tool.
    pub tool: PathBuf,
}

impl Stage {
    /// All parts with the usual limits, using this `plugin-test` program.
    pub fn new(tool: impl Into<PathBuf>) -> Self {
        let cores = std::thread::available_parallelism().map_or(2, |n| n.get());
        Stage { class: None, parts: vec![], strict: false, limit: 0.5, seed: 1, timeout: Duration::from_secs(120), jobs: (cores / 2).clamp(1, 5), tool: tool.into() }
    }
}

/// The result of one part.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Part {
    /// Its name in [`PARTS`].
    pub name: String,
    /// What it proves.
    pub title: String,
    /// What is wrong, in sentences. Empty = passed.
    pub problems: Vec<String>,
    /// What the author should know, though it is no error.
    pub notes: Vec<String>,
    /// What was measured.
    pub facts: Vec<String>,
    /// How long it took.
    pub seconds: f64,
}

impl Part {
    /// True if nothing is wrong.
    pub fn passed(&self) -> bool {
        self.problems.is_empty()
    }
    /// The part as JSON.
    pub fn json(&self) -> Value {
        json!({"name": self.name, "title": self.title, "ok": self.passed(), "problems": self.problems, "notes": self.notes, "facts": self.facts, "seconds": (self.seconds * 100.0).round() / 100.0})
    }
}

/// Runs the parts and gives one result for each, in the order of [`PARTS`].
pub fn run(plugin: impl AsRef<Path>, how: &Stage) -> Result<Vec<Part>> {
    let plugin = plugin.as_ref();
    if let Some(p) = how.parts.iter().find(|p| PARTS.iter().all(|(n, _)| n != p)) {
        return Err(err(format!("There is no part \"{p}\". Parts: {}.", PARTS.map(|p| p.0).join(", "))));
    }
    let chosen: Vec<_> = PARTS.iter().filter(|(n, _)| how.parts.is_empty() || how.parts.iter().any(|p| p == n)).collect();
    let waiting = Mutex::new(chosen.iter().enumerate());
    let results = Mutex::new(vec![Part::default(); chosen.len()]);
    let waiting = &waiting;
    std::thread::scope(|s| {
        for _ in 0..how.jobs.max(1) {
            // The closure gives the lock back before the part runs.
            let take = || waiting.lock().ok().and_then(|mut w| w.next());
            let results = &results;
            s.spawn(move || while let Some((i, (name, title))) = take() {
                let mut part = run_part(plugin, how, name);
                (part.name, part.title) = (name.to_string(), title.to_string());
                if how.strict {
                    let notes = std::mem::take(&mut part.notes);
                    part.problems.extend(notes);
                }
                if let Ok(mut r) = results.lock() {
                    r[i] = part;
                }
            });
        }
    });
    results.into_inner().map_err(|_| err("A part of the stage test broke off."))
}

/// Starts the child for one part and turns whatever happens to it into a result.
fn run_part(plugin: &Path, how: &Stage, name: &str) -> Part {
    let start = Clock::now();
    let mut part = Part::default();
    let mut cmd = Command::new(&how.tool);
    cmd.arg("stage-part").arg(name).arg(plugin).arg(how.limit.to_string()).arg(how.seed.to_string());
    cmd.args(&how.class);
    cmd.env("PADLANE_PLUGINS_SOCK", system::temp(&format!("{name}.sock")));
    let mut child = match cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn() {
        Ok(c) => c,
        Err(e) => {
            part.problems.push(format!("{} can't be started: {e}.", how.tool.display()));
            return part;
        }
    };
    let (out, errors) = (child.stdout.take(), child.stderr.take());
    let (mut at, mut done) = (String::new(), false);
    let (hung, said) = std::thread::scope(|s| {
        let said = s.spawn(|| {
            let mut text = Vec::new();
            if let Some(mut e) = errors {
                let _ = e.read_to_end(&mut text);
            }
            String::from_utf8_lossy(&text).into_owned()
        });
        s.spawn(|| {
            for line in out.map(BufReader::new).into_iter().flat_map(|r| r.split(b'\n')).map_while(|l| l.ok()) {
                let line = String::from_utf8_lossy(&line);
                let Some(v) = line.strip_prefix(MARK).and_then(|l| serde_json::from_str::<Value>(l).ok()) else { continue };
                let text = v["text"].as_str().unwrap_or("").to_string();
                match v["kind"].as_str() {
                    Some("at") => at = text,
                    Some("problem") => part.problems.push(text),
                    Some("note") => part.notes.push(text),
                    Some("fact") => part.facts.push(text),
                    Some("done") => done = true,
                    _ => {}
                }
            }
        });
        let hung = !wait(&mut child, how.timeout);
        (hung, said.join().unwrap_or_default())
    });
    let status = child.wait();
    if hung {
        part.problems.push(format!("The plugin hangs: no end after {:.0} s. It was at: {at}.", how.timeout.as_secs_f64()));
    } else if !done {
        let how_it_ended = match status.as_ref().ok().and_then(|s| s.code()) {
            Some(c) if c > 128 => signal_name(c - 128),
            Some(c) => format!("it ended the process with code {c}"),
            None => "the process was killed".into(),
        };
        let last = said.lines().map(str::trim).filter(|l| !l.is_empty()).take(3).collect::<Vec<_>>().join(" / ");
        let last = if last.is_empty() { last } else { format!(" Its last words: {last}") };
        part.problems.push(format!("The plugin crashed: {how_it_ended}. It was at: {at}.{last}"));
    }
    part.seconds = start.elapsed().as_secs_f64();
    part
}

/// True if the child ended by itself in time; otherwise it is killed.
fn wait(child: &mut Child, timeout: Duration) -> bool {
    let start = Clock::now();
    while start.elapsed() < timeout {
        if !matches!(child.try_wait(), Ok(None)) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let _ = child.kill();
    false
}

fn signal_name(signal: i32) -> String {
    let name = match signal {
        libc::SIGSEGV | libc::SIGBUS => "it used memory that it doesn't own",
        libc::SIGABRT => "it gave up (abort), for example after a panic",
        libc::SIGILL | libc::SIGTRAP => "it ran into an instruction that stops the program",
        libc::SIGFPE => "a calculation that the processor refuses",
        _ => "stopped by a signal",
    };
    format!("{name} (signal {signal})")
}

// ---- From here on: inside the child ----

pub(crate) fn say(kind: &str, text: &str) {
    let line = format!("{MARK}{}\n", json!({"kind": kind, "text": text}));
    let mut out = std::io::stdout().lock();
    let _ = out.write_all(line.as_bytes()).and_then(|_| out.flush());
}

/// Ends the process with 128 + signal. So a crash is quick and quiet: no crash report, no window.
extern "C" fn on_crash(signal: i32) {
    // SAFETY: _exit is allowed in a signal handler.
    unsafe { libc::_exit(128 + signal) }
}

/// Runs one part in this process and prints its result for [`run`]. Only for the tool itself.
#[doc(hidden)]
pub fn child(name: &str, plugin: &Path, limit: f64, seed: u64, class: Option<&str>) {
    // SAFETY: the handler only calls _exit.
    unsafe {
        for s in [libc::SIGSEGV, libc::SIGBUS, libc::SIGABRT, libc::SIGILL, libc::SIGTRAP, libc::SIGFPE] {
            let mut a: libc::sigaction = std::mem::zeroed();
            a.sa_sigaction = on_crash as extern "C" fn(i32) as usize;
            a.sa_flags = libc::SA_ONSTACK;
            libc::sigaction(s, &a, std::ptr::null_mut());
        }
    }
    let t = Test { plugin, class, seed, watch: Watch { limit, ..Watch::default() } };
    let result = match name.split_once('-') {
        Some(("blocks", rate)) => t.blocks(rate.parse().unwrap_or(48000.0)),
        _ => match name {
            "scan" => t.scan(),
            "reload" => t.reload(),
            "signals" => t.signals(),
            "parameters" => t.parameters(),
            "state" => t.state(),
            "host" => t.host(),
            "beats" => t.beats(),
            _ => Err(err(format!("There is no part \"{name}\"."))),
        },
    };
    if let Err(e) = result {
        say("problem", &e.0);
    }
    say("done", "");
}

/// Looks at every block: errors, time, and whether the sound is made of numbers.
#[derive(Default)]
struct Watch {
    limit: f64,
    blocks: u64,
    waits: u64,
    slowest_cpu: f64,
    slowest_wall: f64,
}

impl Watch {
    /// Plays one block. `Ok(false)` = there is NaN or infinity in the output.
    fn play(&mut self, p: &mut Instance, b: &Block, rate: f64) -> Result<bool> {
        let before = system::thread_cpu();
        let wall = p.process(b)?.as_secs_f64();
        let cpu = system::thread_cpu() - before;
        let limit = (b.frames as f64 / rate * self.limit).max(0.001);
        // Time on the clock also counts what other programs do. So only the CPU time decides for a single block,
        // and the clock decides when it happens again and again: then the plugin itself waits for something.
        if cpu > limit && wall > limit {
            return Err(err(format!("One block of {} samples took {:.2} ms of computing. Allowed are {:.2} ms.", b.frames, cpu * 1e3, limit * 1e3)));
        }
        self.blocks += 1;
        self.waits += (wall > limit) as u64;
        self.slowest_cpu = self.slowest_cpu.max(cpu);
        self.slowest_wall = self.slowest_wall.max(wall);
        if self.waits >= 200 && self.waits * 2 > self.blocks {
            return Err(self.waiting()); // clear enough, and going on would take minutes
        }
        Ok((0..p.channels().1).all(|c| p.output(c).iter().all(|x| x.is_finite())))
    }

    fn finish(&self) -> Result<()> {
        say("fact", &format!("{} blocks, the slowest with {:.3} ms of computing ({:.3} ms on the clock)", self.blocks, self.slowest_cpu * 1e3, self.slowest_wall * 1e3));
        if self.waits > 3 && self.waits * 20 > self.blocks {
            return Err(self.waiting());
        }
        Ok(())
    }

    fn waiting(&self) -> crate::Error {
        err(format!("{} of {} blocks took too long on the clock without computing. Something in process() waits: a lock, a file, a sleep.", self.waits, self.blocks))
    }
}

struct Test<'a> {
    plugin: &'a Path,
    class: Option<&'a str>,
    seed: u64,
    watch: Watch,
}

pub(crate) fn setup(sample_rate: f64, max_block: usize) -> Setup {
    Setup { sample_rate, max_block, offline: false, strict: true }
}

impl Test<'_> {
    fn load(&self) -> Result<(Host, Instance)> {
        say("at", "loading the bundle and making an instance");
        let host = Host::load(self.plugin)?;
        let plugin = host.instance_of(self.class)?;
        Ok((host, plugin))
    }

    /// Plays a sound in blocks of the sizes that `size` gives. The output must be made of numbers.
    fn play(&mut self, p: &mut Instance, sound: &Audio, mut size: impl FnMut() -> usize) -> Result<()> {
        let transport = Transport::new(&Script::default(), sound.sample_rate);
        let notes = notes_at_start(p);
        let mut at = 0;
        while at < sound.frames() {
            let frames = size().min(sound.frames() - at);
            let input: Vec<&[f32]> = sound.channels.iter().map(|c| &c[at..at + frames]).collect();
            let notes = if at == 0 { &notes[..] } else { &[] };
            let b = Block { frames, input: &input, notes, context: Some(transport.context(at as u64)), ..Block::default() };
            if !self.watch.play(p, &b, sound.sample_rate)? {
                return Err(err(format!("NaN or infinity in the output, in the block of {frames} samples at sample {at}, though the input was clean.")));
            }
            at += frames;
        }
        Ok(())
    }

    fn scan(self) -> Result<()> {
        // A socket that listens where the plugin would look for Padlane Host: so even a connection that is closed
        // again at once can't hide.
        let path = std::env::var_os("PADLANE_PLUGINS_SOCK").map(PathBuf::from).unwrap_or_else(|| system::temp("scan.sock"));
        let _ = std::fs::remove_file(&path);
        let ear = std::os::unix::net::UnixListener::bind(&path).map_err(|e| err(format!("The test socket can't be opened: {e}.")))?;
        let _ = ear.set_nonblocking(true);
        let (threads, sockets) = (system::threads(), system::files().1);
        let (_host, plugin) = self.load()?;
        say("at", "scanning");
        let names: Vec<_> = plugin.params().iter().map(|p| plugin.text(p.id, p.default)).collect();
        std::thread::sleep(Duration::from_millis(300)); // A thread or a connection may start a little later.
        let (now, open) = (system::threads(), system::files().1);
        let called = ear.accept().is_ok();
        let _ = std::fs::remove_file(&path);
        say("fact", &format!("{} parameters, {} new threads, {} new sockets", names.len(), now.saturating_sub(threads), open.saturating_sub(sockets)));
        if now > threads {
            say("problem", &format!("The scan started {}. Start threads when the plugin is activated.", count(now - threads, "thread")));
        }
        if open > sockets || called {
            say("problem", "The scan opened a connection. Connect when the plugin is activated.");
        }
        Ok(())
    }

    fn reload(mut self) -> Result<()> {
        let sound = Audio::signal(Signal::Noise, 48000.0, 1024);
        let (mut threads, mut files) = (0, 0);
        let mut leaving = Duration::ZERO;
        for i in 1..=50 {
            let (host, mut plugin) = self.load()?;
            say("at", &format!("round {i} of 50"));
            plugin.activate(&setup(48000.0, 128))?;
            self.play(&mut plugin, &sound, || 128)?;
            let start = Clock::now();
            drop(plugin);
            leaving = leaving.max(start.elapsed());
            drop(host);
            if i == 5 {
                // The first rounds may set up things that stay for good reasons.
                (threads, files) = (system::threads_settled(0), system::files().0);
            }
        }
        let (more, open) = (system::threads_settled(threads).saturating_sub(threads), system::files().0.saturating_sub(files));
        if more > 0 {
            say("problem", &format!("{} left behind in 45 rounds.", count(more, "thread")));
        }
        if open > 0 {
            say("problem", &format!("{} left open in 45 rounds.", count(open, "file or connection")));
        }
        let ms = leaving.as_secs_f64() * 1e3;
        say("fact", &format!("Removing an instance took at most {ms:.0} ms"));
        if ms > 50.0 {
            say("note", &format!("Removing an instance took up to {ms:.0} ms, and the DAW stands still for that time. Long work in the background should ask now and then whether it is still wanted."));
        }
        self.watch.finish()
    }

    fn blocks(mut self, rate: f64) -> Result<()> {
        let (_host, mut plugin) = self.load()?;
        let mut rng = Random::new(self.seed);
        for size in SIZES {
            say("at", &format!("blocks of {size} at {rate} Hz"));
            plugin.activate(&setup(rate, size))?;
            let sound = Audio::signal(Signal::Noise, rate, (rate as usize / 10).max(size * 4));
            self.play(&mut plugin, &sound, || size).map_err(|e| err(format!("Blocks of {size} at {rate} Hz: {e}")))?;
        }
        say("at", &format!("changing block sizes at {rate} Hz"));
        plugin.activate(&setup(rate, 4096))?;
        let sound = Audio::signal(Signal::Noise, rate, rate as usize * 5);
        // Small ones and large ones equally often, and all sizes in between.
        self.play(&mut plugin, &sound, || (4096f64.powf(rng.unit())) as usize).map_err(|e| err(format!("Changing block sizes at {rate} Hz: {e}")))?;
        say("fact", &format!("{} fixed sizes and changing ones", SIZES.len()));
        self.watch.finish()
    }

    fn signals(mut self) -> Result<()> {
        let (_host, mut plugin) = self.load()?;
        let rate = 48000.0;
        plugin.activate(&setup(rate, 128))?;
        let transport = Transport::new(&Script::default(), rate);
        for (kind, what) in [(Signal::Silence, "silence"), (Signal::Noise, "noise"), (Signal::Denormals, "denormals"), (Signal::Silence, "silence after sound")] {
            say("at", what);
            let sound = Audio::signal(kind, rate, 48000);
            self.play(&mut plugin, &sound, || 128).map_err(|e| err(format!("With {what}: {e}")))?;
        }
        for (kind, what) in [(Signal::NaN, "NaN"), (Signal::Infinity, "infinity")] {
            say("at", what);
            // A second of bad input, then a second of noise to get well again, then clean sound.
            plugin.activate(&setup(rate, 128))?;
            let bad = Audio::signal(kind, rate, 48000);
            let mut passed_on = false;
            for sound in [bad, Audio::signal(Signal::Noise, rate, 48000 + plugin.latency() as usize)] {
                for at in (0..sound.frames() - 127).step_by(128) {
                    let input: Vec<&[f32]> = sound.channels.iter().map(|c| &c[at..at + 128]).collect();
                    let b = Block { frames: 128, input: &input, context: Some(transport.context(at as u64)), ..Block::default() };
                    passed_on |= !self.watch.play(&mut plugin, &b, rate)?;
                }
            }
            say("at", &format!("clean sound after {what}"));
            let clean = Audio::signal(Signal::Noise, rate, 24000);
            self.play(&mut plugin, &clean, || 128).map_err(|_| err(format!("The plugin doesn't get well again: a second after {what} came in, there is still NaN or infinity in the output.")))?;
            if passed_on {
                say("note", &format!("When {what} comes in, NaN or infinity goes out. The plugin gets well again, but what follows it on the track may not."));
            }
        }
        say("fact", "6 signals");
        self.watch.finish()
    }

    fn parameters(mut self) -> Result<()> {
        let (_host, mut plugin) = self.load()?;
        let ids: Vec<_> = plugin.params().iter().filter(|p| !p.read_only).map(|p| p.id).collect();
        if ids.is_empty() {
            say("fact", "The plugin has no parameters to move");
            return Ok(());
        }
        let (rate, mut rng) = (48000.0, Random::new(self.seed));
        plugin.activate(&setup(rate, 128))?;
        let transport = Transport::new(&Script::default(), rate);
        let sound = Audio::signal(Signal::Noise, rate, 128 * 375);
        let (mut moves, mut keys) = (0, Vec::<i16>::new());
        for n in 0..3750 {
            if n % 100 == 0 {
                say("at", &format!("block {n} of 3750, seed {}", self.seed));
            }
            let mut params: Vec<(u32, usize, f64)> = (0..rng.below(5))
                .map(|_| {
                    // The ends of the range are where most errors are.
                    let v = [0.0, 1.0, rng.unit(), rng.unit()][rng.below(4)];
                    (ids[rng.below(ids.len())], rng.below(128), v)
                })
                .collect();
            params.sort_by_key(|p| p.1);
            params.iter().for_each(|p| plugin.show_value(p.0, p.2));
            moves += params.len();
            let mut notes = Vec::new();
            if plugin.takes_notes() && n % 20 == 0 {
                notes.extend(keys.drain(..).map(|pitch| Note { offset: 0, pitch, velocity: 0.0, on: false }));
                keys.push(24 + rng.below(72) as i16);
                notes.push(Note { offset: 1, pitch: keys[0], velocity: rng.unit() as f32, on: true });
            }
            let at = (n % 375) * 128;
            let input: Vec<&[f32]> = sound.channels.iter().map(|c| &c[at..at + 128]).collect();
            let b = Block { frames: 128, input: &input, params: &params, notes: &notes, context: Some(transport.context(n as u64 * 128)) };
            if !self.watch.play(&mut plugin, &b, rate).map_err(|e| err(format!("In block {n}, seed {}: {e}", self.seed)))? {
                return Err(err(format!("NaN or infinity in the output in block {n}, seed {}. Last moves: {}.", self.seed, moves_text(&plugin, &params))));
            }
        }
        say("fact", &format!("{moves} moves of {} parameters", ids.len()));
        self.watch.finish()
    }

    fn state(mut self) -> Result<()> {
        let (host, mut a) = self.load()?;
        let mut rng = Random::new(self.seed);
        let sound = Audio::signal(Signal::Noise, 48000.0, 12800);
        let moved: Vec<(u32, usize, f64)> = a
            .params()
            .iter()
            .filter(|p| !p.read_only)
            // Away from the default, so that a forgotten value shows.
            .map(|p| (p.id, 0, if p.steps == 1 { 1.0 - p.default.round() } else { (p.default + 0.25 + 0.5 * rng.unit()) % 1.0 }))
            .collect();
        a.activate(&setup(48000.0, 128))?;
        say("at", "moving all parameters");
        moved.iter().for_each(|m| a.show_value(m.0, m.2));
        let input: Vec<&[f32]> = sound.channels.iter().map(|c| &c[..128]).collect();
        self.watch.play(&mut a, &Block { frames: 128, input: &input, params: &moved, ..Block::default() }, 48000.0)?;
        self.play(&mut a, &sound, || 128)?;
        say("at", "saving the state");
        let state = a.save()?;
        // Once next to the first instance, as when a track is duplicated, and once alone, as when a set is opened.
        let before: Vec<f64> = a.params().iter().map(|p| a.value(p.id)).collect();
        let mut kept = Some(a);
        for what in ["next to the first instance", "alone"] {
            if what == "alone" {
                kept = None;
            }
            say("at", &format!("loading the state {what}"));
            let mut b = host.instance_of(self.class)?;
            let told = b.edits().len();
            b.restore(&state)?;
            let mut lost = Vec::new();
            for (p, was) in b.params().iter().zip(&before).filter(|(p, _)| !p.read_only) {
                let is = b.value(p.id);
                if (is - was).abs() <= 1e-4 {
                    continue;
                }
                if (is - p.default).abs() <= 1e-4 {
                    lost.push(p.name.clone());
                } else {
                    say("problem", &format!("Loaded {what}, \"{}\" is {} instead of {}.", p.name, b.text(p.id, is), b.text(p.id, *was)));
                }
            }
            let changed = moved.len();
            if !lost.is_empty() && lost.len() == changed {
                say("problem", &format!("Loaded {what}, no parameter came back. The state is not saved or not loaded."));
            } else if !lost.is_empty() {
                say("note", &format!("Loaded {what}, these are back at their default: {}. Fine if they aren't meant to be saved.", lost.join(", ")));
            }
            b.activate(&setup(48000.0, 128))?;
            self.play(&mut b, &sound, || 128).map_err(|e| err(format!("After loading the state: {e}")))?;
            system::run_main_queue(Duration::from_millis(100));
            if b.edits()[told..].contains(&Edit::Unsaved) {
                say("note", &format!("Loaded {what}, the plugin says at once that there is something to save. The DAW then asks to save a set that nobody changed."));
            }
        }
        drop(kept);
        say("fact", &format!("{} parameters, {} bytes of state", before.len(), state.component.len() + state.controller.len()));
        self.watch.finish()
    }

    fn beats(self) -> Result<()> {
        let path = std::env::var_os("PADLANE_PLUGINS_SOCK").map(PathBuf::from).ok_or_else(|| err("PADLANE_PLUGINS_SOCK is not set."))?;
        let mut host = FakeHost::at(path).map_err(|e| err(format!("The test socket can't be opened: {e}.")))?;
        let (_library, mut plugin) = self.load()?;
        plugin.activate(&setup(48000.0, 512))?;
        let Some((who, targets)) = beats::connect(&mut host)? else { return Ok(()) };
        for size in beats::SIZES {
            say("at", &format!("blocks of {size}"));
            beats::check(&mut plugin, &mut host, &who, &targets, size)?;
        }
        Ok(())
    }

    fn host(mut self) -> Result<()> {
        // `run` has set the variable; nobody listens there yet.
        let path = std::env::var_os("PADLANE_PLUGINS_SOCK").map(PathBuf::from).ok_or_else(|| err("PADLANE_PLUGINS_SOCK is not set."))?;
        let (block, rate) = (128, 48000.0);
        // A first round, since it may set up things that stay for good reasons.
        let (library, mut plugin) = self.load()?;
        plugin.activate(&setup(rate, block))?;
        self.play(&mut plugin, &Audio::signal(Signal::Noise, rate, 4800), || block)?;
        drop(plugin);
        drop(library);
        system::run_main_queue(Duration::from_millis(200));
        let (threads, files) = (system::threads(), system::files().0);

        let (library, mut plugin) = self.load()?;
        plugin.activate(&setup(rate, block))?;
        let shared = Shared::default();
        let (played, visited) = std::thread::scope(|s| {
            let audio = s.spawn(|| play(vec![plugin], (block, rate), &Script::default(), &shared));
            let visited = visits(&path);
            shared.stop.store(true, Relaxed);
            (audio.join(), visited)
        });
        say("at", "unloading");
        // The plugin leaves while the host is still there.
        drop(played.map_err(|_| err("The audio thread broke down."))?);
        drop(library);
        let connected = match visited {
            Ok(host) => host.is_some(),
            Err(e) => {
                say("problem", &e.0);
                true
            }
        };
        let (blocks, late, slowest) = (shared.blocks.load(Relaxed), shared.late.load(Relaxed), shared.slowest_ns.load(Relaxed) as f64 / 1e6);
        say("fact", if connected { "Connects to Padlane Host" } else { "Never connects to Padlane Host" });
        say("fact", &format!("{blocks} blocks in real time, the slowest with {slowest:.3} ms on the clock"));
        // A busy Mac can hold up a block for some ms, but not for this long.
        if slowest > 100.0 || (late > 3 && late * 20 > blocks) {
            say("problem", &format!("{late} of {blocks} blocks took longer than they last, the slowest {slowest:.0} ms. Something in process() waits. Leave the connection to a thread of its own."));
        }
        let (broken, failed) = (shared.broken.load(Relaxed), shared.failed.load(Relaxed));
        if broken > 0 {
            say("problem", &format!("NaN or infinity in the output of {broken} blocks."));
        }
        if failed > 0 {
            say("problem", &format!("process() answered with an error {failed} times."));
        }
        let (more, open) = (system::threads_settled(threads).saturating_sub(threads), system::files().0.saturating_sub(files));
        if more > 0 {
            say("problem", &format!("{} left behind after unloading.", count(more, "thread")));
        }
        if open > 0 {
            say("problem", &format!("{} left open after unloading.", count(open, "file or connection")));
        }
        Ok(())
    }
}

/// How long a plugin may take to find Padlane Host. It looks at least every 2 s.
const FINDS: Duration = Duration::from_secs(3);

/// Plays Padlane Host, which comes and goes. Runs the main queue in between, since plugins leave work there.
/// Gives back the host of the last visit, still connected; `None` = the plugin never connected.
fn visits(path: &Path) -> Result<Option<FakeHost>> {
    let pause = || system::run_main_queue(Duration::from_millis(300));
    let open = || FakeHost::at(path).map_err(|e| err(format!("The test socket can't be opened: {e}.")));
    say("at", "playing without Padlane Host");
    pause();
    say("at", "Padlane Host appears");
    let mut host = open()?;
    let Some(who) = hello(&mut host)?.map(|h| h["instance"].clone()) else { return Ok(None) };
    // Whoever waits for an answer in process() is stuck now.
    say("at", "Padlane Host takes its time to answer");
    pause();
    welcome(&mut host, &who)?;
    let state = ask(&mut host, json!({"op": "get_state", "id": 1, "instance": who}))?;
    if let Some((name, v)) = state["values"].as_object().and_then(|o| o.iter().next()) {
        ask(&mut host, json!({"op": "set", "id": 2, "instance": who, "values": {name: v}}))?;
    }
    say("at", "a line that is no JSON");
    host.send_raw(b"{\"op\": garbage").map_err(lost)?;
    ask(&mut host, json!({"op": "get_state", "id": 3, "instance": who}))?;

    let back = |host: &mut FakeHost, after: &str| {
        say("at", &format!("connecting again after {after}"));
        let hello = hello(host)?.ok_or_else(|| err(format!("After {after}, the plugin didn't connect again within {} s.", FINDS.as_secs())))?;
        let who = hello["instance"].clone();
        welcome(host, &who)?;
        ask(host, json!({"op": "get_state", "id": 1, "instance": who}))
    };
    host.disconnect();
    back(&mut host, "the connection broke")?;
    drop(host);
    say("at", "Padlane Host is gone");
    pause();
    let mut host = open()?;
    back(&mut host, "Padlane Host was gone")?;
    Ok(Some(host))
}

/// The next line that `wanted` accepts. The error says whether there was a connection.
fn line(host: &mut FakeHost, wanted: impl Fn(&Value) -> bool) -> std::result::Result<Value, bool> {
    let (start, step) = (Clock::now(), Duration::from_millis(5));
    let mut connected = false;
    while start.elapsed() < FINDS {
        system::run_main_queue(step);
        connected |= host.accept(step);
        if let Some(msg) = host.next(step).filter(&wanted) {
            return Ok(msg);
        }
    }
    Err(connected)
}

/// The hello of the instance; `None` if nobody connects.
pub(crate) fn hello(host: &mut FakeHost) -> Result<Option<Value>> {
    match line(host, |m| m["ev"] == "hello") {
        Ok(msg) => Ok(Some(msg)),
        Err(false) => Ok(None),
        Err(true) => Err(err(format!("The plugin connected, but said no hello within {} s.", FINDS.as_secs()))),
    }
}

pub(crate) fn welcome(host: &mut FakeHost, who: &Value) -> Result<()> {
    host.send(&json!({"op": "welcome", "instance": who, "host": "test", "status": "active", "why": null})).map_err(lost)
}

/// Sends a request and waits for its answer. An error is an answer too.
pub(crate) fn ask(host: &mut FakeHost, request: Value) -> Result<Value> {
    say("at", &format!("the request {}", request["op"]));
    host.send(&request).map_err(lost)?;
    line(host, |m| (m["ev"] == "ok" || m["ev"] == "error") && m["id"] == request["id"])
        .map_err(|_| err(format!("The plugin didn't answer the request {} within {} s.", request["op"], FINDS.as_secs())))
}

fn lost(e: std::io::Error) -> crate::Error {
    err(format!("The plugin closed the connection: {e}."))
}

/// "1 thread", "2 threads".
fn count(n: usize, what: &str) -> String {
    format!("{n} {what}{}", if n == 1 { "" } else { "s" })
}

fn notes_at_start(p: &Instance) -> Vec<Note> {
    if p.takes_notes() { vec![Note { offset: 0, pitch: 60, velocity: 0.8, on: true }] } else { vec![] }
}

fn moves_text(p: &Instance, moves: &[(u32, usize, f64)]) -> String {
    let name = |id| p.params().iter().find(|p| p.id == id).map_or("?", |p| p.name.as_str());
    let all: Vec<_> = moves.iter().map(|(id, at, v)| format!("{} = {v:.3} at sample {at}", name(*id))).collect();
    if all.is_empty() { "none in this block".into() } else { all.join(", ") }
}
