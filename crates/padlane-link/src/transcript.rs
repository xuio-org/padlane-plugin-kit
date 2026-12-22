//! Plays the part of Padlane Host in the conversations of the contract (`contract/transcripts`, section 9), to
//! test a plugin or a kit.
//!
//! The caller brings a [`Stage`], which does with real instances what the steps say, and lets it connect to the
//! socket of a [`FakeHost`]. Everybody with a socket of their own can play at the same time.
use crate::lines::Lines;
use crate::now_ns;
use serde_json::{json, Value as Json};
use std::collections::{HashMap, VecDeque};
use std::io::{ErrorKind, Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

/// How long an expected line may take.
const PATIENCE: Duration = Duration::from_secs(4);

/// The plugin's side of a test: instances of the demo plugin of the contract. `who` is the name the transcript
/// gives an instance, for example `$uuid1`.
pub trait Stage {
    /// Creates and activates an instance, 48 kHz with blocks of 512. The track has index 0 and colour 0xFF0000.
    fn spawn(&mut self, who: &str, track: Option<&str>, label: Option<&str>);
    fn remove(&mut self, who: &str);
    /// Creates an instance with the saved state of another one, on the same track.
    fn duplicate(&mut self, of: &str, who: &str);
    /// Live moves a parameter. Triggers and holds get 1 or 0, a choice its text.
    fn param(&mut self, who: &str, name: &str, v: &Json);
    fn offline(&mut self, who: &str, on: bool);
    /// What the plugin's host reports from now on.
    fn transport(&mut self, who: &str, playing: bool, bpm: f64, beats: f64);
    /// The value as the audio thread sees it now.
    fn value(&mut self, who: &str, name: &str) -> Json;
}

/// The other end of the socket, moved by hand.
pub struct FakeHost {
    path: PathBuf,
    listener: UnixListener,
    socket: Option<UnixStream>,
    lines: Lines,
    got: VecDeque<Json>,
}

impl FakeHost {
    /// At a new place in the temp folder.
    pub fn new() -> std::io::Result<Self> {
        static COUNT: AtomicU32 = AtomicU32::new(0);
        // Short: the path of a socket has at most 103 bytes.
        let name = format!("pl-{}-{}.sock", std::process::id(), COUNT.fetch_add(1, Ordering::Relaxed));
        Self::at(std::env::temp_dir().join(name))
    }

    /// At this place. So a plugin can look for its host there before it exists. A file that is there is replaced.
    pub fn at(path: impl Into<PathBuf>) -> std::io::Result<Self> {
        let path = path.into();
        let _ = std::fs::remove_file(&path);
        let listener = UnixListener::bind(&path)?;
        listener.set_nonblocking(true)?;
        Ok(FakeHost { path, listener, socket: None, lines: Lines::default(), got: VecDeque::new() })
    }

    /// Where the plugin has to connect.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Waits for a connection if there is none.
    pub fn accept(&mut self, time: Duration) -> bool {
        let end = Instant::now() + time;
        while self.socket.is_none() {
            match self.listener.accept() {
                Ok((s, _)) => {
                    // On macOS it inherits this from the listener.
                    let ready = s.set_nonblocking(false).and_then(|()| s.set_write_timeout(Some(PATIENCE)));
                    self.socket = ready.is_ok().then_some(s);
                    self.lines = Lines::default();
                }
                Err(_) if Instant::now() < end => std::thread::sleep(Duration::from_millis(1)),
                Err(_) => return false,
            }
        }
        true
    }

    /// Sends one line, as it is.
    pub fn send_raw(&mut self, line: &[u8]) -> std::io::Result<()> {
        if !self.accept(PATIENCE) {
            return Err(ErrorKind::NotConnected.into());
        }
        match &mut self.socket {
            Some(s) => s.write_all(&[line, b"\n"].concat()),
            None => Err(ErrorKind::NotConnected.into()),
        }
    }

    pub fn send(&mut self, msg: &Json) -> std::io::Result<()> {
        self.send_raw(msg.to_string().as_bytes())
    }

    /// The next line from the plugin, `None` if nothing came in this time. Accepts a new connection if needed.
    pub fn next(&mut self, time: Duration) -> Option<Json> {
        let end = Instant::now() + time;
        let mut chunk = [0; 64 * 1024];
        loop {
            if let Some(msg) = self.got.pop_front() {
                return Some(msg);
            }
            let left = end.checked_duration_since(Instant::now()).filter(|d| !d.is_zero())?;
            if !self.accept(left) {
                return None;
            }
            let s = self.socket.as_mut()?;
            let _ = s.set_read_timeout(Some(left));
            match s.read(&mut chunk) {
                Ok(0) => self.socket = None,
                Ok(n) => {
                    let got = &mut self.got;
                    let broken = || json!({"ev": "a line that is no JSON"});
                    self.lines.take(&chunk[..n], |l| got.push_back(l.and_then(|l| serde_json::from_slice(l).ok()).unwrap_or_else(broken)));
                }
                Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::Interrupted) => {}
                Err(_) => self.socket = None,
            }
        }
    }

    /// Breaks the connection. The plugin comes back by itself.
    pub fn disconnect(&mut self) {
        self.socket = None;
        self.got.clear();
    }
}

impl Drop for FakeHost {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// Does this transcript have a part for the plugin?
pub fn is_for_plugin(transcript: &str) -> bool {
    let first: Json = transcript.lines().next().and_then(|l| serde_json::from_str(l).ok()).unwrap_or_default();
    first["sides"].as_array().is_some_and(|s| s.contains(&json!("plugin")))
}

/// Plays one transcript, given as its text. `manifest` is the one of the demo plugin. The error says at which line
/// something else happened.
pub fn play(host: &mut FakeHost, transcript: &str, manifest: &str, stage: &mut dyn Stage) -> Result<(), String> {
    let manifest = serde_json::from_str(manifest).map_err(|e| format!("manifest: {e}"))?;
    let mut p = Player { host, manifest, known: Known::default() };
    for (i, line) in transcript.lines().enumerate().filter(|(_, l)| !l.trim().is_empty()) {
        let step: Json = serde_json::from_str(line).map_err(|e| format!("line {}: {e}", i + 1))?;
        p.step(&step, stage).map_err(|e| format!("line {}: {e}\n  {}", i + 1, short(&step)))?;
    }
    Ok(())
}

fn short(j: &Json) -> String {
    j.to_string().chars().take(600).collect()
}

struct Player<'a> {
    host: &'a mut FakeHost,
    manifest: Json,
    known: Known,
}

/// What the placeholders stand for.
#[derive(Clone, Default)]
struct Known {
    names: HashMap<String, String>,
    /// By instance: the last `rev`, and the one of the last delta or whole state.
    revs: HashMap<String, (u64, u64)>,
    /// Requests for a whole state, by id.
    whole: Vec<u64>,
}

impl Player<'_> {
    fn step(&mut self, step: &Json, stage: &mut dyn Stage) -> Result<(), String> {
        match step["dir"].as_str() {
            Some("#") => Ok(()),
            Some(">") => {
                let msg = self.fill(&step["msg"]);
                if matches!(msg["op"].as_str(), Some("subscribe" | "get_state")) {
                    self.known.whole.extend(msg["id"].as_u64());
                }
                self.host.send(&msg).map_err(|e| format!("can't send: {e}"))
            }
            Some("<") => self.expect_lines(step),
            Some("!") if step["side"] == "host" => Ok(()),
            Some("!") => self.act(step, stage),
            _ => Err("unknown dir".into()),
        }
    }

    fn act(&mut self, step: &Json, stage: &mut dyn Stage) -> Result<(), String> {
        let text = |key: &str| step[key].as_str().unwrap_or("");
        let number = |key: &str| step[key].as_f64().unwrap_or(0.0);
        let time = Duration::from_millis(step["ms"].as_u64().unwrap_or(0));
        let (who, name) = (text("as"), text("name"));
        match text("do") {
            "spawn" => stage.spawn(who, step["track"].as_str(), step["label"].as_str()),
            "remove" => stage.remove(who),
            "duplicate" => stage.duplicate(text("of"), who),
            "param" => stage.param(who, name, &step["v"]),
            "offline" => stage.offline(who, step["on"] == true),
            "transport" => stage.transport(who, step["playing"] == true, number("bpm"), number("beats")),
            "sleep" => std::thread::sleep(time),
            "disconnect" => self.host.disconnect(),
            "quiet" => {
                let end = Instant::now() + time;
                while let Some(msg) = self.host.next(end.saturating_duration_since(Instant::now())) {
                    if msg["ev"] != "log" {
                        return Err(format!("it should be quiet, but this came: {}", short(&msg)));
                    }
                }
            }
            "expect" => {
                let end = Instant::now() + Duration::from_millis(100);
                loop {
                    let v = stage.value(who, name);
                    if same(&v, &step["v"]) {
                        break;
                    }
                    if Instant::now() > end {
                        return Err(format!("the audio thread sees {v}"));
                    }
                    std::thread::sleep(Duration::from_millis(1));
                }
            }
            other => return Err(format!("unknown step {other}")),
        }
        Ok(())
    }

    fn expect_lines(&mut self, step: &Json) -> Result<(), String> {
        let mut wanted = step["any_order"].as_array().cloned().unwrap_or_else(|| vec![step["msg"].clone()]);
        let skip = step["skip"].as_array().cloned().unwrap_or_default();
        let end = Instant::now() + PATIENCE;
        while !wanted.is_empty() {
            let Some(msg) = self.host.next(end.saturating_duration_since(Instant::now())) else { return Err("nothing came".into()) };
            if msg["ev"] == "log" {
                continue;
            }
            self.known.check_base(&msg)?;
            let mut why = String::new();
            let found = wanted.iter().position(|want| {
                let mut known = self.known.clone();
                match known.compare(want, &msg, "", &msg, &self.manifest) {
                    Ok(()) => {
                        self.known = known;
                        true
                    }
                    Err(e) => {
                        why = e;
                        false
                    }
                }
            });
            self.known.remember(&msg);
            match found {
                Some(i) => drop(wanted.remove(i)),
                None if skip.contains(&msg["ev"]) => {}
                None => return Err(format!("{why}; this came: {}", short(&msg))),
            }
        }
        Ok(())
    }

    /// A line to send, with the placeholders filled in.
    fn fill(&self, v: &Json) -> Json {
        match v {
            Json::String(s) if s == "$str" => json!("Test"),
            Json::String(s) => json!(self.known.names.get(s).unwrap_or(s)),
            Json::Object(o) => o.iter().map(|(k, v)| (k.clone(), self.fill(v))).collect(),
            Json::Array(a) => a.iter().map(|v| self.fill(v)).collect(),
            _ => v.clone(),
        }
    }
}

impl Known {
    fn revs(&self, msg: &Json) -> (u64, u64) {
        self.revs.get(msg["instance"].as_str().unwrap_or("")).copied().unwrap_or_default()
    }

    /// Every delta must continue where the last one ended, also those a transcript skips.
    fn check_base(&self, msg: &Json) -> Result<(), String> {
        let last = self.revs(msg).1;
        if msg["ev"] == "delta" && msg["base"] != last {
            return Err(format!("the base must be {last}; this came: {}", short(msg)));
        }
        Ok(())
    }

    fn remember(&mut self, msg: &Json) {
        let instance = msg["instance"].as_str().unwrap_or("").to_string();
        if msg["ev"] == "hello" {
            self.revs.remove(&instance);
        }
        if let Some(rev) = msg["rev"].as_u64() {
            let whole = msg["ev"] == "ok" && msg["id"].as_u64().is_some_and(|id| self.whole.contains(&id)) && !msg["values"].is_null();
            let known = self.revs.entry(instance).or_default();
            known.0 = rev;
            if whole || msg["ev"] == "delta" {
                known.1 = rev;
            }
        }
        if msg["ev"] == "ok" || msg["ev"] == "error" {
            self.whole.retain(|id| msg["id"] != *id);
        }
    }

    /// Everything in `want` must be in `got`; there may be more.
    fn compare(&mut self, want: &Json, got: &Json, at: &str, msg: &Json, manifest: &Json) -> Result<(), String> {
        let ok = match (want, got) {
            (Json::String(s), _) if s.starts_with('$') => match &s[1..] {
                "any" => !got.is_null(),
                "num" => got.is_number(),
                "str" => got.is_string(),
                "sha" => got.as_str().is_some_and(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())),
                "manifest" => same(got, manifest),
                "now" => got.as_u64().is_some_and(|t| t.abs_diff(now_ns()) <= 50_000_000),
                "rev" => got.as_u64().is_some_and(|r| r >= self.revs(msg).0),
                "last" => got.as_u64() == Some(self.revs(msg).1),
                _ => match (self.names.get(s), got.as_str()) {
                    (Some(known), Some(got)) => known == got,
                    // A new name is a new instance.
                    (None, Some(new)) if self.names.values().all(|v| v != new) => self.names.insert(s.clone(), new.into()).is_none(),
                    _ => false,
                },
            },
            (Json::Object(w), Json::Object(g)) => {
                for (k, w) in w {
                    let Some(g) = g.get(k) else { return Err(format!("{at}{k} is missing")) };
                    self.compare(w, g, &format!("{at}{k}."), msg, manifest)?;
                }
                true
            }
            _ => same(want, got),
        };
        if ok { Ok(()) } else { Err(format!("{} should be {}", at.trim_end_matches('.'), short(want))) }
    }
}

/// 1 and 1.0 are the same number.
fn same(a: &Json, b: &Json) -> bool {
    match (a, b) {
        (Json::Number(a), Json::Number(b)) => a.as_f64().zip(b.as_f64()).is_some_and(|(a, b)| (a - b).abs() <= 1e-9 * a.abs().max(1.0)),
        (Json::Array(a), Json::Array(b)) => a.len() == b.len() && a.iter().zip(b).all(|(a, b)| same(a, b)),
        (Json::Object(a), Json::Object(b)) => a.len() == b.len() && a.iter().all(|(k, v)| b.get(k).is_some_and(|b| same(v, b))),
        _ => a == b,
    }
}
