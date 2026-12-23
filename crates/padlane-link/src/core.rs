//! What the connection does, without the connection: lines and time go in, lines and calls come out. So the tests
//! need neither a socket nor a clock.
use crate::link::{Endpoint, Info, Level, Seat, Status};
use crate::outbox::{Kind, Outbox};
use crate::{Anchor, Sample, PROTO};
use base64::{engine::general_purpose::STANDARD, Engine};
use padlane_model::{Code, Command, CommandClass, Cursor, Delta, Fit, Gesture, Id, PluginError, State, StreamKind, Value};
use serde_json::{json, Map, Value as Json};
use std::collections::{BTreeMap, VecDeque};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::Arc;

pub const MS: u64 = 1_000_000;
pub const SEC: u64 = 1000 * MS;
/// An open gesture without a message ends after this.
const GESTURE: u64 = 10 * SEC;
/// An anchor is repeated after this, even if nothing changed.
const REPEAT: u64 = 2 * SEC;
/// Deltas wait this long for the answer of a running command, so that it usually comes first.
const HOLD_BACK: u64 = 250 * MS;
/// Requests of one instance that wait for its running command.
const WAITING: usize = 64;
const EVENTS_PER_SEC: usize = 50;
/// The contract allows 20. One is kept for the report about what was left out.
const LOGS_PER_SEC: usize = 19;
const CAPS: [&str; 6] = ["state-1", "commands-1", "events-1", "streams-1", "logs-1", "beat-1"];

/// What comes from the other threads of the plugin.
pub enum Input {
    Join(u64, Arc<Seat>),
    Leave(u64),
    Event(u64, String, Value),
    Log(u64, Level, String),
    Done(Done),
}

/// A command for the control thread.
pub struct Job {
    /// The connection it came from: the answer to an old one is thrown away.
    connection: u64,
    who: u64,
    id: u64,
    endpoint: Arc<dyn Endpoint>,
    pub command: String,
    args: Value,
}

pub struct Done {
    connection: u64,
    who: u64,
    id: u64,
    command: String,
    result: Result<Value, PluginError>,
}

impl Job {
    /// Runs the author's code.
    pub fn run(self) -> Done {
        let Job { connection, who, id, endpoint, command, args } = self;
        let result = guard(&command, || endpoint.command(&command, &args));
        Done { connection, who, id, command, result }
    }
}

/// Runs code of the plugin's author. A panic becomes an error, and the plugin goes on.
fn guard<T>(what: &str, f: impl FnOnce() -> Result<T, PluginError>) -> Result<T, PluginError> {
    catch_unwind(AssertUnwindSafe(f)).unwrap_or_else(|panic| {
        let text = panic.downcast_ref::<&str>().copied().or_else(|| panic.downcast_ref::<String>().map(String::as_str));
        Err(PluginError::new(Code::Panic, format!("{what} panicked: {}", text.unwrap_or("no message"))))
    })
}

/// At most `max` in any second.
struct Limit {
    max: usize,
    times: VecDeque<u64>,
    lost: u32,
}

impl Limit {
    fn new(max: usize) -> Self {
        Limit { max, times: VecDeque::new(), lost: 0 }
    }

    fn allow(&mut self, now: u64) -> bool {
        while self.times.front().is_some_and(|t| t + SEC <= now) {
            self.times.pop_front();
        }
        let ok = self.times.len() < self.max;
        if ok { self.times.push_back(now) } else { self.lost += 1 }
        ok
    }
}

struct Subscription {
    every: u64,
    /// No delta before this.
    due: u64,
}

struct Running {
    every: u64,
    due: u64,
    /// What the Host has, and since when.
    last: Option<(Sample, u64)>,
    /// A wrong value was reported already.
    told: bool,
}

struct Inst {
    seat: Arc<Seat>,
    /// What the Host knows from hello, info and track. `None` before hello.
    sent: Option<Info>,
    said_duplicate: bool,
    active: bool,
    subscription: Option<Subscription>,
    cursor: Cursor,
    streams: BTreeMap<String, Running>,
    /// Open gestures and when their last message came.
    gestures: BTreeMap<Id, u64>,
    /// Since when a command runs.
    call: Option<u64>,
    waiting: VecDeque<Json>,
    events: Limit,
    logs: Limit,
    next_report: u64,
}

impl Inst {
    fn new(seat: Arc<Seat>) -> Self {
        Inst {
            seat,
            sent: None,
            said_duplicate: false,
            active: false,
            subscription: None,
            cursor: Cursor::default(),
            streams: BTreeMap::new(),
            gestures: BTreeMap::new(),
            call: None,
            waiting: VecDeque::new(),
            events: Limit::new(EVENTS_PER_SEC),
            logs: Limit::new(LOGS_PER_SEC),
            next_report: 0,
        }
    }

    fn offline(&self) -> bool {
        self.seat.info().offline
    }

    /// Nobody in Padlane holds or moves anything any more.
    fn let_go(&mut self) {
        let store = self.seat.endpoint.store();
        let _ = guard("a listener", || {
            store.release_all_remote();
            store.end_gestures(&store.open_gestures());
            Ok(())
        });
        if self.offline() {
            store.forget_presses();
        }
        self.gestures.clear();
    }

    /// Everything the Host asked for is over.
    fn quiet(&mut self) {
        self.active = false;
        self.let_go();
        self.subscription = None;
        for name in std::mem::take(&mut self.streams).into_keys() {
            self.want(&name, false);
        }
    }

    fn want(&self, name: &str, on: bool) {
        let _ = guard(name, || {
            self.seat.endpoint.stream_wanted(name, on);
            Ok(())
        });
    }
}

#[derive(Default)]
pub struct Core {
    insts: BTreeMap<u64, Inst>,
    connected: bool,
    /// Counts the connections.
    connection: u64,
    pub out: Outbox,
    /// Commands to run; the caller takes them.
    pub jobs: Vec<Job>,
}

impl Core {
    pub fn is_empty(&self) -> bool {
        self.insts.is_empty()
    }

    pub fn connected(&mut self) {
        self.connected = true;
        self.connection += 1;
        self.out = Outbox::default();
    }

    pub fn disconnected(&mut self) {
        self.connected = false;
        self.out = Outbox::default();
        for i in self.insts.values_mut() {
            i.quiet();
            i.sent = None;
            i.call = None;
            i.waiting.clear();
            i.seat.set_status(Status::Off);
        }
    }

    pub fn input(&mut self, now: u64, input: Input) {
        match input {
            Input::Join(who, seat) => drop(self.insts.insert(who, Inst::new(seat))),
            Input::Leave(who) => {
                let Some(mut i) = self.insts.remove(&who) else { return };
                i.quiet();
                i.seat.set_status(Status::Off);
                if i.sent.is_some() {
                    self.out.push(Kind::Must, &json!({"ev": "bye", "instance": i.seat.id}));
                }
            }
            Input::Event(who, name, data) => {
                let Some(i) = self.insts.get_mut(&who).filter(|i| i.active) else { return };
                if i.events.allow(now) {
                    let msg = json!({"ev": "event", "instance": i.seat.id, "name": name, "data": data.to_json()});
                    if !self.out.push(Kind::Event(who), &msg) {
                        self.log(now, who, Level::Error, &format!("The event {name} is too large."));
                    }
                }
            }
            Input::Log(who, level, msg) => self.log(now, who, level, &msg),
            Input::Done(done) => self.done(now, done),
        }
    }

    fn log(&mut self, now: u64, who: u64, level: Level, msg: &str) {
        let Some(i) = self.insts.get_mut(&who).filter(|i| i.active) else { return };
        if i.logs.allow(now) {
            let msg: String = msg.chars().take(2000).collect();
            self.out.push(Kind::Event(who), &json!({"ev": "log", "instance": i.seat.id, "level": level.name(), "msg": msg}));
        }
    }

    /// A line from the Host was longer than allowed and is gone.
    pub fn line_too_long(&mut self) {
        self.refuse(None, None, PluginError::new(Code::TooLarge, "A line was longer than 1 MB and was left out."));
    }

    // ---- requests ----

    pub fn line(&mut self, now: u64, line: &[u8]) {
        let msg: Json = match serde_json::from_slice(line) {
            Ok(Json::Object(o)) => Json::Object(o),
            _ => return self.refuse(None, None, PluginError::new(Code::BadJson, "This line is no JSON object.")),
        };
        let id = msg["id"].as_u64().filter(|id| *id > 0);
        let instance = msg["instance"].as_str();
        let who = self.insts.iter().find(|(_, i)| i.sent.is_some() && Some(&*i.seat.id) == instance).map(|(who, _)| *who);
        let op = msg["op"].as_str().unwrap_or("");
        if op == "welcome" {
            if let Some(i) = who.and_then(|who| self.insts.get_mut(&who)) {
                welcome(i, &msg);
            }
            return;
        }
        let refuse = |core: &mut Core, code, text: String| core.refuse(id, instance, PluginError::new(code, text));
        let Some(id) = id else { return refuse(self, Code::BadArgs, format!("The request \"{op}\" has no id.")) };
        let at_once = matches!(op, "manifest" | "hold" | "stream" | "unstream" | "set_label");
        if !at_once && !matches!(op, "subscribe" | "unsubscribe" | "get_state" | "set" | "trigger" | "call") {
            return refuse(self, Code::UnknownOp, format!("This plugin doesn't know the request \"{op}\"."));
        }
        let Some((who, i)) = who.and_then(|who| Some((who, self.insts.get_mut(&who)?))) else {
            return refuse(self, Code::UnknownInstance, "There is no such instance here.".into());
        };
        if op == "manifest" {
            // As text, because `sha` belongs to exactly these bytes.
            let line = format!(r#"{{"ev":"ok","id":{id},"instance":"{}","manifest":{}}}"#, i.seat.id, i.seat.manifest);
            self.out.push_line(Kind::Must, line);
        } else if !i.active {
            refuse(self, Code::Denied, "Padlane didn't let this plugin in yet.".into());
        } else if at_once || (i.call.is_none() && i.waiting.is_empty()) {
            self.request(now, who, id, &msg);
        } else if i.waiting.len() < WAITING {
            i.waiting.push_back(msg);
        } else {
            refuse(self, Code::Busy, "Too many requests wait for a command that still runs.".into());
        }
    }

    fn refuse(&mut self, id: Option<u64>, instance: Option<&str>, e: PluginError) {
        let mut msg = json!({"ev": "error", "code": e.code.to_string(), "msg": e.msg});
        if let Some(id) = id {
            msg["id"] = json!(id);
        }
        if let Some(instance) = instance {
            msg["instance"] = json!(instance);
        }
        self.out.push(Kind::Must, &msg);
    }

    /// Answers, `ok` with these fields or `error`. True if it was `ok`.
    fn answer(&mut self, who: u64, id: u64, result: Result<Map<String, Json>, PluginError>) -> bool {
        let Some(i) = self.insts.get(&who) else { return false };
        let instance = i.seat.id.clone();
        let e = match result {
            Ok(mut fields) => {
                fields.extend([("ev".into(), json!("ok")), ("id".into(), json!(id)), ("instance".into(), json!(instance))]);
                if self.out.push(Kind::Must, &Json::Object(fields)) {
                    return true;
                }
                PluginError::new(Code::TooLarge, "The answer is larger than 4 MB.")
            }
            Err(e) => e,
        };
        self.refuse(Some(id), Some(&instance), e);
        false
    }

    fn request(&mut self, now: u64, who: u64, id: u64, msg: &Json) {
        let Some(i) = self.insts.get_mut(&who) else { return };
        let endpoint = i.seat.endpoint.clone();
        let store = endpoint.store();
        let op = msg["op"].as_str().unwrap_or("");
        let mut state = None;
        let result = match op {
            "subscribe" | "get_state" => {
                let mut cursor = Cursor::default();
                let fields = state_fields(store.snapshot(&mut cursor));
                state = Some(cursor);
                Ok(fields)
            }
            "unsubscribe" => {
                i.subscription = None;
                Ok(Map::new())
            }
            "call" => match i.call(msg) {
                Ok((command, args)) => {
                    i.call = Some(now);
                    self.jobs.push(Job { connection: self.connection, who, id, endpoint, command, args });
                    return;
                }
                Err(e) => Err(e),
            },
            _ => guard("a listener", || match op {
                "set" => i.set(now, msg),
                "trigger" => i.trigger(msg),
                "hold" => i.hold(msg),
                "stream" => i.stream(now, msg),
                "unstream" => i.unstream(msg),
                _ => i.set_label(msg),
            }),
        };
        let ok = self.answer(who, id, result);
        if let (true, Some(cursor), Some(i)) = (ok, state, self.insts.get_mut(&who)) {
            // The next delta starts at this state. If it was too large to send, everything stays as it was.
            i.cursor = cursor;
            if op == "subscribe" {
                i.subscription = Some(Subscription { every: period(rate(&msg["maxHz"], 30.0)), due: now });
            }
        }
    }

    fn done(&mut self, now: u64, done: Done) {
        let Done { connection, who, id, command, result } = done;
        let Some(i) = self.insts.get_mut(&who).filter(|_| connection == self.connection && self.connected) else { return };
        i.call = None;
        let store = i.seat.endpoint.store();
        let result = result.and_then(|reply| {
            let reply = store.manifest().find_command(&command).map_or(Ok(Value::Null), |c| c.check_reply(&reply));
            reply.map_err(|e| PluginError::own("bad_reply", format!("{command} gave a wrong answer: {}", e.msg)))
        });
        let fields = result.map(|data| Map::from_iter([("rev".into(), json!(store.rev())), ("data".into(), data.to_json())]));
        self.answer(who, id, fields);
        while let Some(i) = self.insts.get_mut(&who).filter(|i| i.call.is_none()) {
            let Some(msg) = i.waiting.pop_front() else { break };
            let id = msg["id"].as_u64().unwrap_or(0);
            if i.active {
                self.request(now, who, id, &msg);
            } else {
                self.answer(who, id, Err(PluginError::new(Code::Denied, "Padlane didn't let this plugin in.")));
            }
        }
    }

    // ---- time ----

    /// Sends what is due. Returns when to come back at the latest.
    pub fn tick(&mut self, now: u64) -> u64 {
        let mut next = u64::MAX;
        if !self.connected {
            return next;
        }
        for who in std::mem::take(&mut self.out.lost) {
            if let Some(i) = self.insts.get_mut(&who) {
                i.events.lost += 1;
            }
        }
        if std::mem::take(&mut self.out.lost_stream) {
            self.insts.values_mut().flat_map(|i| i.streams.values_mut()).for_each(|s| s.last = None);
        }
        let everybody: Vec<u64> = self.insts.keys().copied().collect();
        for who in everybody {
            self.tell_info(who);
            let Some(i) = self.insts.get_mut(&who).filter(|i| i.active) else { continue };
            let over: Vec<Id> = i.gestures.iter().filter(|(_, t)| **t + GESTURE <= now).map(|(id, _)| *id).collect();
            if !over.is_empty() {
                i.seat.endpoint.store().end_gestures(&over);
                i.gestures.retain(|id, _| !over.contains(id));
            }
            next = i.gestures.values().fold(next, |next, t| next.min(t + GESTURE));
            next = next.min(self.send_delta(now, who)).min(self.send_streams(now, who)).min(self.report(now, who));
        }
        next
    }

    /// hello, or what changed since.
    fn tell_info(&mut self, who: u64) {
        let Some(i) = self.insts.get_mut(&who) else { return };
        let (info, instance) = (i.seat.info().clone(), &i.seat.id);
        let track = |info: &Info| info.track.as_ref().map(|t| json!({"name": t.name, "index": t.index, "colour": t.colour}));
        let Some(sent) = i.sent.replace(info.clone()) else {
            let m = i.seat.endpoint.store().manifest();
            let duplicate = i.seat.duplicate && !std::mem::replace(&mut i.said_duplicate, true);
            let hello = json!({
                "ev": "hello", "proto": PROTO, "kind": m.kind, "name": m.name, "version": m.version, "sha": i.seat.sha,
                "instance": instance, "duplicate": duplicate, "caps": CAPS, "label": info.label, "track": track(&info),
                "sampleRate": info.sample_rate, "maxBlock": info.max_block, "offline": info.offline,
            });
            self.out.push(Kind::Must, &hello);
            return;
        };
        if sent == info {
            return;
        }
        let mut msg = json!({"ev": "info", "instance": instance});
        let mut put = |key: &str, changed: bool, v: Json| {
            if changed {
                msg[key] = v;
            }
        };
        put("label", sent.label != info.label, json!(info.label));
        put("sampleRate", sent.sample_rate != info.sample_rate, json!(info.sample_rate));
        put("maxBlock", sent.max_block != info.max_block, json!(info.max_block));
        put("offline", sent.offline != info.offline, json!(info.offline));
        if msg.as_object().is_some_and(|o| o.len() > 2) {
            self.out.push(Kind::Must, &msg);
        }
        if sent.track != info.track {
            self.out.push(Kind::Must, &json!({"ev": "track", "instance": instance, "track": track(&info)}));
        }
        if info.offline && !sent.offline {
            // Again: a press may have been on its way when the instance released everything.
            i.let_go();
        }
        if sent.offline && !info.offline {
            i.streams.values_mut().for_each(|s| s.last = None);
        }
    }

    fn send_delta(&mut self, now: u64, who: u64) -> u64 {
        let Some(i) = self.insts.get_mut(&who) else { return u64::MAX };
        let Some(sub) = &mut i.subscription else { return u64::MAX };
        let from = i.call.map_or(sub.due, |since| sub.due.max(since + HOLD_BACK));
        if now < from {
            return from;
        }
        // One that still waits means the Host is slow. Then the changes gather in the store, which is the merging.
        // The audio thread can't wake us, so without news we look again after the same time.
        if !self.out.has_delta(who) {
            if let Some(delta) = i.seat.endpoint.store().changes_since(&mut i.cursor) {
                sub.due = now + sub.every;
                let (due, instance) = (sub.due, i.seat.id.clone());
                self.push_delta(who, &instance, delta);
                return due;
            }
        }
        now + sub.every
    }

    /// In several parts if it is too long for one line. All but the first have base = rev.
    fn push_delta(&mut self, who: u64, instance: &str, mut d: Delta) {
        let mut msg = json!({"ev": "delta", "instance": instance, "base": d.base, "rev": d.rev, "set": object(&d.set)});
        if !d.text.is_empty() {
            msg["text"] = json!(d.text);
        }
        if self.out.push(Kind::Delta(who), &msg) || d.set.len() < 2 {
            return;
        }
        let middle = d.set.keys().nth(d.set.len() / 2).cloned().unwrap_or_default();
        let second = Delta { base: d.rev, rev: d.rev, set: d.set.split_off(&middle), text: d.text.split_off(&middle) };
        self.push_delta(who, instance, d);
        self.push_delta(who, instance, second);
    }

    fn send_streams(&mut self, now: u64, who: u64) -> u64 {
        let mut next = u64::MAX;
        let mut wrong = Vec::new();
        let Some(i) = self.insts.get_mut(&who) else { return next };
        if i.offline() {
            return next;
        }
        let endpoint = i.seat.endpoint.clone();
        for (name, s) in &mut i.streams {
            if now >= s.due {
                // From when it was due, so that being late now and then doesn't lower the rate.
                s.due = if now - s.due < s.every { s.due } else { now } + s.every;
                let sample = guard(name, || Ok(endpoint.stream(name))).and_then(|v| v.map(|v| fit(&endpoint, name, v)).transpose());
                match sample {
                    Ok(Some(new)) if s.last.as_ref().is_none_or(|(old, at)| is_news(old, &new, now + s.every - at)) => {
                        let v = match &new {
                            Sample::Value(v) => v.to_json(),
                            Sample::Anchor(a) => a.to_json(),
                            Sample::Bins(b) => Json::from(STANDARD.encode(b)),
                        };
                        let msg = json!({"ev": "stream", "instance": i.seat.id, "name": name, "v": v});
                        self.out.push(Kind::Stream(who, name.clone()), &msg);
                        s.last = Some((new, now));
                    }
                    Err(e) if !s.told => {
                        s.told = true;
                        wrong.push(format!("The stream {name} is wrong: {}", e.msg));
                    }
                    _ => {}
                }
            }
            next = next.min(s.due);
        }
        wrong.iter().for_each(|w| self.log(now, who, Level::Error, w));
        next
    }

    /// Says how much was left out, once a second.
    fn report(&mut self, now: u64, who: u64) -> u64 {
        let Some(i) = self.insts.get_mut(&who) else { return u64::MAX };
        if (i.events.lost, i.logs.lost) == (0, 0) {
            return u64::MAX;
        }
        if now >= i.next_report {
            i.next_report = now + SEC;
            let (events, logs) = (std::mem::take(&mut i.events.lost), std::mem::take(&mut i.logs.lost));
            let msg = format!("Too much at once: {events} events and {logs} log lines were left out.");
            self.out.push(Kind::Must, &json!({"ev": "log", "instance": i.seat.id, "level": "warn", "code": "left_out", "msg": msg}));
            return u64::MAX;
        }
        i.next_report
    }
}

fn welcome(i: &mut Inst, msg: &Json) {
    let why = || msg["why"].as_str().unwrap_or("").to_string();
    let status = match msg["status"].as_str() {
        Some("active") => Status::Active,
        Some("refused") => Status::Refused(why()),
        _ => Status::Waiting(why()),
    };
    if status == Status::Active {
        i.active = true;
    } else if i.active {
        i.quiet();
    }
    i.seat.set_status(status);
}

impl Inst {
    fn set(&mut self, now: u64, msg: &Json) -> Result<Map<String, Json>, PluginError> {
        self.not_offline()?;
        let gesture = match &msg["gesture"] {
            Json::Null => Gesture::Whole,
            Json::String(s) if s == "begin" => Gesture::Begin,
            Json::String(s) if s == "change" => Gesture::Change,
            Json::String(s) if s == "end" => Gesture::End,
            _ => return Err(bad("gesture must be begin, change or end.")),
        };
        let Value::Object(values) = Value::from_json(&msg["values"]) else { return Err(bad("values must be an object.")) };
        let store = self.seat.endpoint.store();
        if let Some(beat) = beat(msg)? {
            if gesture != Gesture::Whole {
                return Err(bad("gesture and beat don't go together."));
            }
            return store.set_many_at(&values, beat).map(state_fields);
        }
        let taken = store.set_many(&values, gesture)?;
        let open = store.open_gestures();
        self.gestures.extend(values.keys().filter_map(|name| store.id(name)).map(|id| (id, now)));
        self.gestures.retain(|id, _| open.contains(id));
        Ok(state_fields(taken))
    }

    fn trigger(&mut self, msg: &Json) -> Result<Map<String, Json>, PluginError> {
        let id = self.find(msg, "trigger")?;
        self.not_offline()?;
        let store = self.seat.endpoint.store();
        let rev = match beat(msg)? {
            Some(beat) => store.trigger_at(id, beat)?,
            None => {
                store.trigger(id);
                store.rev()
            }
        };
        Ok(Map::from_iter([("rev".into(), json!(rev))]))
    }

    fn hold(&mut self, msg: &Json) -> Result<Map<String, Json>, PluginError> {
        let id = self.find(msg, "hold")?;
        let on = msg["on"].as_bool().ok_or_else(|| bad("on must be true or false."))?;
        let by = msg["by"].as_str().ok_or_else(|| bad("by must be a text."))?;
        if on {
            self.not_offline()?;
        }
        let store = self.seat.endpoint.store();
        let rev = match beat(msg)? {
            Some(beat) => store.hold_at(id, by, on, beat)?,
            None => store.hold(id, by, on)?,
        };
        Ok(Map::from_iter([("rev".into(), json!(rev))]))
    }

    /// The trigger or hold a request names.
    fn find(&self, msg: &Json, what: &str) -> Result<Id, PluginError> {
        let store = self.seat.endpoint.store();
        let name = msg["name"].as_str().ok_or_else(|| bad("name must be a text."))?;
        let right = |id: &Id| if what == "hold" { store.is_hold(*id) } else { store.is_trigger(*id) };
        store.id(name).filter(right).ok_or_else(|| unknown(what, name))
    }

    /// Checks a call and gives the command with its arguments.
    fn call(&self, msg: &Json) -> Result<(String, Value), PluginError> {
        let name = msg["command"].as_str().ok_or_else(|| bad("command must be a text."))?;
        let manifest = self.seat.endpoint.store().manifest();
        let command: &Command = manifest.find_command(name).ok_or_else(|| unknown("command", name))?;
        if command.class != CommandClass::Read {
            self.not_offline()?;
        }
        Ok((name.into(), command.check_args(&Value::from_json(&msg["args"]))?))
    }

    fn stream(&mut self, now: u64, msg: &Json) -> Result<Map<String, Json>, PluginError> {
        let name = msg["name"].as_str().ok_or_else(|| bad("name must be a text."))?;
        let manifest = self.seat.endpoint.store().manifest();
        let most = manifest.find_stream(name).ok_or_else(|| unknown("stream", name))?.hz;
        let hz = rate(&msg["hz"], most).min(most);
        // A stream that runs already starts again: the first value comes right after the answer.
        let new = self.streams.insert(name.into(), Running { every: period(hz), due: now, last: None, told: false }).is_none();
        if new {
            self.want(name, true);
        }
        Ok(Map::from_iter([("hz".into(), json!(hz))]))
    }

    fn unstream(&mut self, msg: &Json) -> Result<Map<String, Json>, PluginError> {
        let name = msg["name"].as_str().ok_or_else(|| bad("name must be a text."))?;
        self.seat.endpoint.store().manifest().find_stream(name).ok_or_else(|| unknown("stream", name))?;
        if self.streams.remove(name).is_some() {
            self.want(name, false);
        }
        Ok(Map::new())
    }

    fn set_label(&mut self, msg: &Json) -> Result<Map<String, Json>, PluginError> {
        let label = match msg.get("label") {
            Some(Json::Null) => None,
            Some(Json::String(s)) if s.chars().count() <= 64 => Some(s.clone()),
            Some(Json::String(_)) => return Err(PluginError::new(Code::Range, "A label has at most 64 characters.")),
            _ => return Err(bad("label must be a text or null.")),
        };
        self.seat.set_label(label);
        Ok(Map::new())
    }

    fn not_offline(&self) -> Result<(), PluginError> {
        if self.offline() { Err(PluginError::new(Code::Offline, "Live is rendering. Nothing can be changed until it is done.")) } else { Ok(()) }
    }
}

/// The song position at which a request acts. `None`: at once.
fn beat(msg: &Json) -> Result<Option<f64>, PluginError> {
    match &msg["beat"] {
        Json::Null => Ok(None),
        v => v.as_f64().filter(|b| b.is_finite()).map(Some).ok_or_else(|| bad("beat must be a number.")),
    }
}

fn bad(msg: &str) -> PluginError {
    PluginError::new(Code::BadArgs, msg)
}

fn unknown(what: &str, name: &str) -> PluginError {
    PluginError::new(Code::UnknownName, format!("There is no {what} \"{name}\"."))
}

/// A wished rate, moved into what is allowed.
fn rate(wish: &Json, otherwise: f64) -> f64 {
    wish.as_f64().unwrap_or(otherwise).clamp(1.0, 60.0)
}

fn period(hz: f64) -> u64 {
    (SEC as f64 / hz) as u64
}

fn object(values: &BTreeMap<String, Value>) -> Json {
    Json::Object(values.iter().map(|(k, v)| (k.clone(), v.to_json())).collect())
}

fn state_fields(s: State) -> Map<String, Json> {
    Map::from_iter([("rev".into(), json!(s.rev)), ("values".into(), object(&s.values)), ("text".into(), json!(s.text))])
}

/// Checks what the plugin gave for a stream.
fn fit(endpoint: &Arc<dyn Endpoint>, name: &str, sample: Sample) -> Result<Sample, PluginError> {
    match (endpoint.store().manifest().find_stream(name).map(|s| &s.kind), sample) {
        (Some(StreamKind::Value(ty)), Sample::Value(v)) => Ok(Sample::Value(ty.take(&v, Fit::Nearest, name)?)),
        (Some(StreamKind::Anchor { .. }), Sample::Anchor(a)) if Anchor::is_finite(&a) => Ok(Sample::Anchor(a)),
        (Some(StreamKind::Anchor { .. }), Sample::Anchor(_)) => Err(bad("a number is infinite or not a number.")),
        (Some(StreamKind::Bins { len, .. }), Sample::Bins(b)) if b.len() == *len => Ok(Sample::Bins(b)),
        (Some(StreamKind::Bins { len, .. }), Sample::Bins(b)) => Err(bad(&format!("it has {len} points, but {} came.", b.len()))),
        _ => Err(bad("what came isn't of the kind that the manifest says.")),
    }
}

/// Does the Host need `new`, if it has `old` and the next chance is `age` after it?
fn is_news(old: &Sample, new: &Sample, age: u64) -> bool {
    match (old, new) {
        (Sample::Anchor(old), Sample::Anchor(new)) => age > REPEAT || !old.predicts(new),
        _ => old != new,
    }
}

#[cfg(test)]
mod tests;
