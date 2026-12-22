//! The command line tool `plugin-test`.

use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::time::{Duration, Instant};

use padlane_plugin_test::{endurance, null_test, onsets, run_main_queue, stage, stay_alone, window::set_dark, Audio, Error, Host, Render, Result, Run, Script, INFINITE_TAIL};
use serde_json::{json, Value};

const HELP: &str = "\
plugin-test runs a VST3 plugin without a DAW and checks what it plays.

  plugin-test info <plugin.vst3>
      What is in the bundle: plugins, parameters, latency, tail.
  plugin-test render <plugin.vst3> --out <out.wav> [--in <in.wav>] [--script <script.json>]
      Plays a sound and a script through the plugin, faster than real time.
      --block 128, --rate <Hz>, --tail <seconds>, --compensate (cut the latency), --live (not as an export)
  plugin-test null <a.wav> <b.wav> [--tolerance 0]
      Are two sounds the same? Says where they differ first, and by how much.
  plugin-test onsets <a.wav>
      Where clicks and drum hits begin.
  plugin-test compare <plugin.vst3> [--script <script.json>] [--in <in.wav>]
      Renders the same with several block sizes; every hit must stay in its place.
      --blocks 64,128,512, --within 1 (samples), --null <tolerance> (the sound must be the same too)
      The same size twice (--blocks 128,128 --null 0) tests that two runs are equal.
  plugin-test endurance <plugin.vst3>
      Many instances in real time: CPU, memory, blocks that take too long. One minute if you don't say more.
      --instances 8, --threads 1, --block 128, --rate 48000, --minutes 1 (or --seconds), --log <log.json>,
      --allow-late 0, --max-growth 2 (MB)
  plugin-test stage <plugin.vst3>
      Everything a plugin must survive before it goes on a stage, in about a minute.
      --part <name> (more than once), --strict (notes are failures too), --limit 50 (percent of a block's time),
      --seed 1, --timeout 120 (seconds per part), --jobs <n>
  plugin-test picture <plugin.vst3> <out.png> [--dark]
      What the window of the plugin looks like, without showing it.
  plugin-test run <plugin.vst3 or library>
      Keeps the plugin running outside a DAW until Ctrl-C, so that you can control it through the link.
      --for <seconds>, --count 1 (instances), --tempo 120, --stop (the transport stands still), --block 512, --rate 48000
      It connects to the socket in PADLANE_PLUGINS_SOCK. Without that it needs --real-host: then it talks to the
      Padlane Host that runs on this Mac.

For all: --json for machines, --class <name> if the bundle has more than one plugin.
Exit code 0 = everything passed, 1 = something failed, 2 = it couldn't be tested.
The script format is described in the documentation of the library (module `script`) and in the README.";

/// The command line, taken apart. Every option that is used is removed, so what is left over is a mistake.
struct Args {
    plain: Vec<String>,
    options: Vec<(String, Option<String>)>,
}

impl Args {
    fn new(words: impl Iterator<Item = String>) -> Args {
        const SWITCHES: [&str; 9] = ["dark", "stop", "real-host", "json", "compensate", "live", "strict", "help", "version"];
        let (mut plain, mut options, mut words) = (vec![], vec![], words);
        while let Some(w) = words.next() {
            match w.strip_prefix("--") {
                Some(name) if SWITCHES.contains(&name) => options.push((name.to_string(), None)),
                Some(name) => options.push((name.to_string(), words.next())),
                None => plain.push(w),
            }
        }
        Args { plain, options }
    }
    fn switch(&mut self, name: &str) -> bool {
        let before = self.options.len();
        self.options.retain(|o| o.0 != name);
        self.options.len() != before
    }
    fn text(&mut self, name: &str) -> Result<Option<String>> {
        let Some(i) = self.options.iter().position(|o| o.0 == name) else { return Ok(None) };
        self.options.remove(i).1.map(Some).ok_or_else(|| Error(format!("--{name} needs a value.")))
    }
    fn number<T: std::str::FromStr>(&mut self, name: &str) -> Result<Option<T>> {
        let Some(t) = self.text(name)? else { return Ok(None) };
        t.parse().map(Some).map_err(|_| Error(format!("--{name} needs a number, not \"{t}\".")))
    }
    fn file(&mut self, what: &str) -> Result<PathBuf> {
        if self.plain.is_empty() {
            return Err(Error(format!("{what} is missing. See plugin-test --help.")));
        }
        Ok(self.plain.remove(0).into())
    }
    fn end(&self) -> Result<()> {
        match (self.options.first(), self.plain.first()) {
            (Some((o, _)), _) => Err(Error(format!("--{o} is unknown here. See plugin-test --help."))),
            (_, Some(p)) => Err(Error(format!("\"{p}\" is too much. See plugin-test --help."))),
            _ => Ok(()),
        }
    }
}

/// What a command found out.
struct Outcome {
    ok: bool,
    text: String,
    json: Value,
}

fn main() -> ExitCode {
    let mut args = Args::new(std::env::args().skip(1));
    if args.plain.is_empty() {
        println!("{}", if args.switch("version") { env!("CARGO_PKG_VERSION") } else { HELP });
        return ExitCode::SUCCESS;
    }
    if args.switch("help") {
        println!("{HELP}");
        return ExitCode::SUCCESS;
    }
    let command = args.plain.remove(0);
    if command == "stage-part" {
        let [name, plugin, limit, seed, class @ ..] = &args.plain[..] else { return ExitCode::from(2) };
        stage::child(name, Path::new(plugin), limit.parse().unwrap_or(0.5), seed.parse().unwrap_or(1), class.first().map(String::as_str));
        return ExitCode::SUCCESS;
    }
    // `run` is the only one that wants to be heard, and says itself by whom.
    if command != "run" {
        stay_alone();
    }
    let as_json = args.switch("json");
    let result = match command.as_str() {
        "info" => info(args),
        "render" => render(args),
        "null" => null(args),
        "onsets" => find_onsets(args),
        "compare" => compare(args),
        "endurance" => endure(args, as_json),
        "stage" => stage_test(args),
        "picture" => picture(args),
        "run" => keep_running(args, as_json),
        other => Err(Error(format!("\"{other}\" is no command. See plugin-test --help."))),
    };
    match result {
        Ok(mut o) => {
            if as_json {
                o.json["command"] = json!(command);
                o.json["ok"] = json!(o.ok);
                println!("{}", o.json);
            } else {
                println!("{}", o.text);
            }
            ExitCode::from(!o.ok as u8)
        }
        Err(e) => {
            if as_json {
                println!("{}", json!({"command": command, "ok": false, "error": e.0}));
            } else {
                eprintln!("{e}");
            }
            ExitCode::from(2)
        }
    }
}

fn info(mut args: Args) -> Result<Outcome> {
    let (path, class) = (args.file("The plugin")?, args.text("class")?);
    args.end()?;
    let host = Host::load(&path)?;
    let mut plugin = host.instance_of(class.as_deref())?;
    plugin.activate(&Default::default())?;
    let (ins, outs) = plugin.channels();
    let tail = if plugin.tail() == INFINITE_TAIL { "endless".into() } else { format!("{} samples", plugin.tail()) };
    let mut text = String::new();
    for c in host.classes() {
        text += &format!("{} {} ({}) by {}\n", c.name, c.version, c.categories, c.vendor);
    }
    text += &format!("{ins} channels in, {outs} out, notes: {}, latency {} samples, tail {tail}.\n", if plugin.takes_notes() { "yes" } else { "no" }, plugin.latency());
    text += &format!("{} parameters:", plugin.params().len());
    for p in plugin.params() {
        text += &format!("\n  {} = {}{}", p.name, plugin.text(p.id, p.default), if p.read_only { " (read only)" } else { "" });
    }
    let json = json!({
        "classes": host.classes().iter().map(|c| json!({"name": c.name, "vendor": c.vendor, "version": c.version, "categories": c.categories})).collect::<Vec<_>>(),
        "inputs": ins, "outputs": outs, "notes": plugin.takes_notes(), "latency": plugin.latency(), "tail": plugin.tail(),
        "parameters": plugin.params().iter().map(|p| json!({
            "id": p.id, "name": p.name, "unit": p.unit, "steps": p.steps, "default": p.default,
            "text": plugin.text(p.id, p.default), "automate": p.automate, "readOnly": p.read_only,
        })).collect::<Vec<_>>(),
    });
    Ok(Outcome { ok: true, text, json })
}

fn picture(mut args: Args) -> Result<Outcome> {
    let (path, out, class, dark) = (args.file("The plugin")?, args.file("The picture")?, args.text("class")?, args.switch("dark"));
    args.end()?;
    let host = Host::load(&path)?;
    let mut plugin = host.instance_of(class.as_deref())?;
    plugin.activate(&Default::default())?;
    set_dark(dark);
    let mut window = plugin.window()?.ok_or_else(|| Error("The plugin has no window.".into()))?;
    window.open()?;
    run_main_queue(Duration::from_millis(500));
    let picture = window.picture()?;
    picture.write(&out)?;
    let (width, height) = (picture.width, picture.height);
    Ok(Outcome { ok: true, text: format!("{}: {width} x {height} pixels.", out.display()), json: json!({"out": out, "width": width, "height": height}) })
}

/// The options that `render` and `compare` share: the plugin, the input and how to render.
fn render_options(args: &mut Args) -> Result<(Host, Option<Audio>, Render)> {
    let path = args.file("The plugin")?;
    let how = Render {
        class: args.text("class")?,
        sample_rate: args.number("rate")?,
        script: args.text("script")?.map(Script::read).transpose()?,
        tail: args.number("tail")?.unwrap_or(0.0),
        compensate: args.switch("compensate"),
        offline: !args.switch("live"),
        ..Render::default()
    };
    let input = args.text("in")?.map(Audio::read).transpose()?;
    Ok((Host::load(path)?, input, how))
}

fn render(mut args: Args) -> Result<Outcome> {
    let (host, input, mut how) = render_options(&mut args)?;
    how.block = args.number("block")?.unwrap_or(how.block);
    let out = args.text("out")?.ok_or_else(|| Error("--out <out.wav> is missing.".into()))?;
    args.end()?;
    let r = host.render(&how, input.as_ref())?;
    r.audio.write(&out)?;
    let (seconds, took) = (r.audio.seconds(), r.took.as_secs_f64());
    let bad = r.audio.first_not_finite();
    let mut text = format!("{out}: {seconds:.2} s, peak {:.3}, {:.0} times faster than real time, slowest block {:.0} us.", r.audio.peak(), seconds / took, r.slowest.as_secs_f64() * 1e6);
    if let Some((sample, channel)) = bad {
        text += &format!("\nFAILED: NaN or infinity from sample {sample} on (channel {}).", channel + 1);
    }
    let json = json!({"out": out, "seconds": seconds, "samples": r.audio.frames(), "sampleRate": r.audio.sample_rate, "peak": r.audio.peak(),
        "latency": r.latency, "speed": seconds / took, "slowestUs": r.slowest.as_secs_f64() * 1e6, "firstNotFinite": bad.map(|b| b.0)});
    Ok(Outcome { ok: bad.is_none(), text, json })
}

fn null(mut args: Args) -> Result<Outcome> {
    let (a, b) = (Audio::read(args.file("The first sound")?)?, Audio::read(args.file("The second sound")?)?);
    let tolerance = args.number("tolerance")?.unwrap_or(0.0);
    args.end()?;
    let n = null_test(&a, &b, tolerance);
    let silent = a.peak() == 0.0 && b.peak() == 0.0;
    let place = |d: Option<padlane_plugin_test::Difference>| d.map(|d| json!({"sample": d.sample, "seconds": d.seconds, "channel": d.channel, "size": if d.size.is_finite() { json!(d.size) } else { json!("infinite") }}));
    let json = json!({"first": place(n.first), "worst": place(n.worst), "count": n.count, "shape": n.shape, "silent": silent, "tolerance": tolerance});
    Ok(Outcome { ok: n.passed(), text: format!("{n}{}", if silent { " But both are silent." } else { "" }), json })
}

fn find_onsets(mut args: Args) -> Result<Outcome> {
    let a = Audio::read(args.file("The sound")?)?;
    args.end()?;
    let found = onsets(&a);
    let mut text = format!("{} hits.", found.len());
    for s in &found {
        text += &format!("\n  sample {s} ({:.4} s)", *s as f64 / a.sample_rate);
    }
    Ok(Outcome { ok: true, text, json: json!({"onsets": found, "sampleRate": a.sample_rate}) })
}

fn compare(mut args: Args) -> Result<Outcome> {
    let (host, input, how) = render_options(&mut args)?;
    let blocks = args.text("blocks")?.unwrap_or("64,128,512".into());
    let blocks: Vec<usize> = blocks.split(',').map(|b| b.trim().parse().ok().filter(|b| *b > 0)).collect::<Option<_>>()
        .filter(|b: &Vec<_>| b.len() > 1)
        .ok_or_else(|| Error("--blocks needs at least two sizes, like 64,128,512.".into()))?;
    let (within, null) = (args.number("within")?.unwrap_or(1), args.number("null")?);
    args.end()?;
    let all = host.compare_blocks(&how, input.as_ref(), &blocks, within, null)?;
    let line = |c: &padlane_plugin_test::Compared| format!("{} blocks of {}: {}", if c.ok { "ok    " } else { "FAILED" }, c.block, c.text);
    let text = all.iter().map(line).collect::<Vec<_>>().join("\n");
    let json = json!({"within": within, "results": all.iter().map(|c| json!({"block": c.block, "ok": c.ok, "hits": c.hits, "text": c.text})).collect::<Vec<_>>()});
    Ok(Outcome { ok: all.iter().all(|c| c.ok), text, json })
}

fn endure(mut args: Args, quiet: bool) -> Result<Outcome> {
    let path = args.file("The plugin")?;
    let d = endurance::Endurance::default();
    let minutes = args.number::<f64>("minutes")?.map(|m| m * 60.0);
    let how = endurance::Endurance {
        class: args.text("class")?,
        instances: args.number("instances")?.unwrap_or(d.instances),
        threads: args.number("threads")?.unwrap_or(d.threads),
        block: args.number("block")?.unwrap_or(d.block),
        sample_rate: args.number("rate")?.unwrap_or(d.sample_rate),
        seconds: args.number("seconds")?.or(minutes).unwrap_or(d.seconds),
        allow_late: args.number("allow-late")?.unwrap_or(d.allow_late),
        max_growth_mb: args.number("max-growth")?.unwrap_or(d.max_growth_mb),
    };
    let log = args.text("log")?;
    args.end()?;
    let host = Host::load(path)?;
    let r = endurance::run(&host, &how, |m| {
        if !quiet {
            eprintln!("{:6.0} s  CPU {:5.1} %  memory {:.1} MB  slowest {:.0} us  too slow {}", m.seconds, m.cpu, m.memory_mb, m.slowest_us, m.late);
        }
    })?;
    if let Some(log) = &log {
        std::fs::write(log, format!("{:#}\n", r.json())).map_err(|e| Error(format!("Can't write {log}: {e}.")))?;
    }
    Ok(Outcome { ok: r.passed(), text: r.to_string(), json: r.json() })
}

fn stage_test(mut args: Args) -> Result<Outcome> {
    let path = args.file("The plugin")?;
    let me = std::env::current_exe().map_err(|e| Error(format!("The tool can't find itself: {e}.")))?;
    let mut how = stage::Stage::new(me);
    how.class = args.text("class")?;
    while let Some(p) = args.text("part")? {
        how.parts.push(p);
    }
    how.strict = args.switch("strict");
    how.limit = args.number::<f64>("limit")?.map_or(how.limit, |p| p / 100.0);
    how.seed = args.number("seed")?.unwrap_or(how.seed);
    how.timeout = args.number::<f64>("timeout")?.map_or(how.timeout, |s| Duration::from_secs_f64(s.clamp(0.1, 1e6)));
    how.jobs = args.number("jobs")?.unwrap_or(how.jobs);
    args.end()?;
    if !path.exists() {
        return Err(Error(format!("Can't find {}.", path.display())));
    }
    let parts = stage::run(&path, &how)?;
    let mut lines = Vec::new();
    for p in &parts {
        lines.push(format!("{} {} ({}, {:.1} s)", if p.passed() { "ok    " } else { "FAILED" }, p.title, p.name, p.seconds));
        lines.extend(p.problems.iter().map(|t| format!("         {t}")));
        lines.extend(p.notes.iter().map(|t| format!("         Note: {t}")));
        lines.extend(p.facts.iter().map(|t| format!("         {t}")));
    }
    let failed = parts.iter().filter(|p| !p.passed()).count();
    lines.push(if failed == 0 { format!("Passed: all {} parts.", parts.len()) } else { format!("Failed: {failed} of {} parts.", parts.len()) });
    Ok(Outcome { ok: failed == 0, text: lines.join("\n"), json: json!({"parts": parts.iter().map(|p| p.json()).collect::<Vec<_>>()}) })
}

/// Set by Ctrl-C and by a polite `kill`.
static STOP: AtomicBool = AtomicBool::new(false);

extern "C" fn stop(signal: libc::c_int) {
    STOP.store(true, Relaxed);
    // SAFETY: allowed in a signal handler. The second Ctrl-C ends the program at once, if the plugin hangs.
    unsafe { libc::signal(signal, libc::SIG_DFL) };
}

fn keep_running(mut args: Args, quiet: bool) -> Result<Outcome> {
    let path = args.file("The plugin")?;
    let d = Run::default();
    let how = Run {
        class: args.text("class")?,
        count: args.number("count")?.unwrap_or(d.count),
        block: args.number("block")?.unwrap_or(d.block),
        sample_rate: args.number("rate")?.unwrap_or(d.sample_rate),
        tempo: args.number("tempo")?.unwrap_or(d.tempo),
        playing: !args.switch("stop"),
    };
    let seconds = args.number::<f64>("for")?;
    let real = args.switch("real-host");
    args.end()?;
    let socket = match std::env::var_os("PADLANE_PLUGINS_SOCK").filter(|s| !s.is_empty()) {
        Some(s) => PathBuf::from(s),
        None if real => {
            let home = std::env::var_os("HOME").ok_or_else(|| Error("HOME is not set.".into()))?;
            let s = Path::new(&home).join("Library/Application Support/Padlane/plugins.sock");
            // Loading a plugin points it away from the real Host, unless a path is set.
            std::env::set_var("PADLANE_PLUGINS_SOCK", &s);
            s
        }
        None => {
            return Err(Error(
                "PADLANE_PLUGINS_SOCK is not set, so the plugin would talk to the real Padlane Host on this Mac. \
                 If you want that, add --real-host. If not, set PADLANE_PLUGINS_SOCK to the socket of your test."
                    .into(),
            ))
        }
    };
    let host = Host::load(path)?;
    // SAFETY: the handler only touches an atomic and calls signal().
    unsafe {
        libc::signal(libc::SIGINT, stop as *const () as libc::sighandler_t);
        libc::signal(libc::SIGTERM, stop as *const () as libc::sighandler_t);
    }
    if !quiet {
        let end = seconds.map_or("Ctrl-C ends it.".to_string(), |s| format!("It ends after {s} s or with Ctrl-C."));
        println!("Socket: {}\n{} x {} running. {end}", socket.display(), how.count, how.class.as_deref().unwrap_or(&host.classes()[0].name));
    }
    let start = Instant::now();
    padlane_plugin_test::run(&host, &how, || !STOP.load(Relaxed) && seconds.is_none_or(|s| start.elapsed().as_secs_f64() < s))?;
    let ran = start.elapsed().as_secs_f64();
    Ok(Outcome { ok: true, text: format!("Stopped after {ran:.1} s."), json: json!({"socket": socket, "seconds": ran, "count": how.count}) })
}
