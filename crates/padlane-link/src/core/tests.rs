//! The limits and the bad cases of the contract, with a clock moved by hand. The normal ones are in the transcripts.
use super::*;
use padlane_model::{Edit, Manifest, Store, Type};
use std::sync::atomic::{AtomicU64, Ordering::SeqCst};
use std::sync::Mutex;

const DEMO: &str = include_str!("../../../../contract/demo.manifest.json");

/// The demo plugin of the contract, as far as these tests need it.
struct Demo {
    store: Arc<Store>,
    now: AtomicU64,
    /// Of the playhead.
    per_sec: Mutex<f64>,
    level: Mutex<f64>,
    wanted: Mutex<Vec<(String, bool)>>,
}

impl Endpoint for Demo {
    fn store(&self) -> &Arc<Store> {
        &self.store
    }

    fn command(&self, name: &str, _args: &Value) -> Result<Value, PluginError> {
        match name {
            "peek" => Ok(Value::object([("rolls", 7i64)])),
            "capture" => Ok(Value::object([("surprise", 1i64)])),
            _ => panic!("boom, as asked"),
        }
    }

    fn stream(&self, name: &str) -> Option<Sample> {
        if name == "level" {
            return Some(Sample::Value(Value::from(*self.level.lock().unwrap())));
        }
        if name == "scope" {
            // The level says how many points come; the manifest wants 256.
            return Some(Sample::Bins(vec![128; *self.level.lock().unwrap() as usize]));
        }
        let (at_ns, per_sec) = (self.now.load(SeqCst), *self.per_sec.lock().unwrap());
        let pos = at_ns as f64 / SEC as f64 * per_sec;
        let fields = Value::object([("slot", 0i64), ("pass", 0i64)]);
        Some(Sample::Anchor(Anchor { pos, per_sec, at_ns, running: true, length: None, fields, next: None }))
    }

    fn stream_wanted(&self, name: &str, on: bool) {
        self.wanted.lock().unwrap().push((name.into(), on));
    }
}

/// One instance, called "one", and the time.
struct Test {
    core: Core,
    demo: Arc<Demo>,
    seat: Arc<Seat>,
    now: u64,
}

impl Test {
    fn new(manifest: Manifest) -> Self {
        let store = Store::new(manifest).unwrap();
        let demo = Arc::new(Demo { store, now: AtomicU64::new(0), per_sec: Mutex::new(2.0), level: Mutex::new(0.25), wanted: Mutex::default() });
        let seat = Seat::for_test("one", demo.clone());
        let mut t = Test { core: Core::default(), demo, seat, now: 100 * SEC };
        t.core.input(t.now, Input::Join(1, t.seat.clone()));
        t
    }

    /// Connected and let in.
    fn active() -> Self {
        let mut t = Test::new(Manifest::from_json(DEMO).unwrap());
        t.connect();
        t
    }

    fn connect(&mut self) {
        self.core.connected();
        assert_eq!(evs(&self.tick()), ["hello"]);
        self.welcome("active");
    }

    fn welcome(&mut self, status: &str) {
        self.send(json!({"op": "welcome", "status": status, "why": "because"}));
    }

    fn send(&mut self, mut msg: Json) {
        msg["instance"] = json!("one");
        self.core.line(self.now, msg.to_string().as_bytes());
    }

    /// Sends a request and gives what came at once.
    fn ask(&mut self, msg: Json) -> Vec<Json> {
        self.send(msg);
        self.out()
    }

    /// Everything that waits to be written.
    fn out(&mut self) -> Vec<Json> {
        let mut all = Vec::new();
        while let Some(line) = self.core.out.next() {
            assert!(line.len() <= 4 << 20);
            let n = line.len();
            all.push(serde_json::from_slice(line).unwrap());
            self.core.out.wrote(n);
        }
        all
    }

    fn tick(&mut self) -> Vec<Json> {
        self.demo.now.store(self.now, SeqCst);
        self.core.tick(self.now);
        self.out()
    }

    /// Goes on for `time`, waking up whenever the core wants to. Gives what came, with the time.
    fn run(&mut self, time: u64) -> Vec<(u64, Json)> {
        let (end, mut all) = (self.now + time, Vec::new());
        loop {
            self.demo.now.store(self.now, SeqCst);
            let next = self.core.tick(self.now);
            all.extend(self.out().into_iter().map(|m| (self.now, m)));
            if next > end {
                self.now = end;
                return all;
            }
            assert!(next > self.now, "it would spin");
            self.now = next;
        }
    }

    /// Runs the command that waits and hands in its result.
    fn finish(&mut self) -> Vec<Json> {
        let done = self.core.jobs.remove(0).run();
        self.core.input(self.now, Input::Done(done));
        self.out()
    }

    fn id(&self, name: &str) -> Id {
        self.demo.store.id(name).unwrap()
    }

    fn fill_is_on(&self) -> bool {
        self.demo.store.is_on(self.id("fill"))
    }
}

fn evs(lines: &[Json]) -> Vec<&str> {
    lines.iter().map(|l| l["ev"].as_str().unwrap()).collect()
}

/// The ids of the answers, with the code if it is an error.
fn answers(lines: &[Json]) -> Vec<(u64, &str)> {
    lines.iter().map(|l| (l["id"].as_u64().unwrap_or(0), l["code"].as_str().unwrap_or("ok"))).collect()
}

fn hold(id: u64, on: bool) -> Json {
    json!({"op": "hold", "id": id, "name": "fill", "on": on, "by": "finger"})
}

fn depth(id: u64, v: f64, gesture: Json) -> Json {
    json!({"op": "set", "id": id, "values": {"depth": v}, "gesture": gesture})
}

fn call(id: u64, command: &str) -> Json {
    json!({"op": "call", "id": id, "command": command})
}

#[test]
fn whoever_is_shut_out_holds_nothing_any_more() {
    for how in ["refused", "waiting", "connection lost"] {
        let mut t = Test::active();
        let all = [hold(1, true), depth(2, 0.9, json!("begin")), json!({"op": "subscribe", "id": 3}), json!({"op": "stream", "id": 4, "name": "level"})];
        for msg in all {
            assert_eq!(evs(&t.ask(msg)), ["ok"]);
        }
        assert!(t.fill_is_on());
        if how == "connection lost" {
            t.core.disconnected();
            assert_eq!(t.seat.status(), Status::Off);
            t.connect();
        } else {
            t.welcome(how);
            let status = if how == "refused" { Status::Refused("because".into()) } else { Status::Waiting("because".into()) };
            assert_eq!(t.seat.status(), status);
            assert_eq!(answers(&t.ask(hold(5, true))), [(5, "denied")]);
        }
        assert!(!t.fill_is_on(), "{how}");
        assert!(t.demo.store.open_gestures().is_empty(), "{how}");
        assert_eq!(*t.demo.wanted.lock().unwrap(), [("level".to_string(), true), ("level".to_string(), false)]);
        // Let in again, it starts with nothing: no deltas and streams nobody asked for.
        t.welcome("active");
        t.demo.store.set(t.id("depth"), 0.1);
        assert_eq!(t.run(SEC), []);
        assert_eq!(answers(&t.ask(hold(6, true))), [(6, "ok")]);
    }
}

#[test]
fn a_release_passes_when_everything_else_has_to_wait() {
    let mut t = Test::active();
    t.ask(hold(1, true));
    assert_eq!(t.ask(call(2, "peek")), [] as [Json; 0]);
    for i in 0..64 {
        assert_eq!(t.ask(depth(100 + i, i as f64 / 100.0, Json::Null)), [] as [Json; 0]);
    }
    assert_eq!(answers(&t.ask(depth(200, 1.0, Json::Null))), [(200, "busy")]);
    assert_eq!(answers(&t.ask(hold(3, false))), [(3, "ok")]);
    assert!(!t.fill_is_on());
    // Then everybody gets an answer, in order.
    let lines = t.finish();
    assert_eq!(lines[0]["data"], json!({"rolls": 7}));
    let wanted: Vec<_> = [2].into_iter().chain(100..164).map(|id| (id, "ok")).collect();
    assert_eq!(answers(&lines), wanted);
    assert_eq!(t.demo.store.get(t.id("depth")), 0.63);
}

#[test]
fn a_trigger_comes_after_what_was_set_before_it() {
    let mut t = Test::active();
    let before = t.demo.store.get(t.id("slot"));
    assert_eq!(t.ask(call(1, "peek")), [] as [Json; 0]);
    t.ask(json!({"op": "set", "id": 2, "values": {"slot": 3}}));
    t.ask(json!({"op": "trigger", "id": 3, "name": "roll"}));
    assert_eq!((t.demo.store.get(t.id("slot")), t.demo.store.take_triggers(t.id("roll"))), (before, 0));
    assert_eq!(answers(&t.finish()), [(1, "ok"), (2, "ok"), (3, "ok")]);
    assert_eq!((t.demo.store.get(t.id("slot")), t.demo.store.take_triggers(t.id("roll"))), (3.0, 1));
}

#[test]
fn a_forgotten_gesture_ends_after_10_s() {
    let mut t = Test::active();
    t.ask(depth(1, 0.1, json!("begin")));
    t.run(6 * SEC);
    t.ask(depth(2, 0.2, json!("change")));
    t.run(10 * SEC - 1);
    assert_eq!(t.demo.store.open_gestures(), [t.id("depth")]);
    t.run(1);
    assert!(t.demo.store.open_gestures().is_empty());
    let edits: Vec<Edit> = t.demo.store.take_live_edits().iter().map(|e| e.edit).collect();
    assert_eq!(edits, [Edit::Begin, Edit::Change(0.1), Edit::Change(0.2), Edit::End]);
}

#[test]
fn an_answer_for_an_old_connection_is_thrown_away() {
    let mut t = Test::active();
    t.ask(call(1, "peek"));
    t.core.disconnected();
    t.connect();
    // The new connection counts from 1 again.
    t.ask(call(1, "peek"));
    t.ask(depth(2, 0.9, Json::Null));
    assert_eq!(t.finish(), [] as [Json; 0]);
    assert_eq!(answers(&t.finish()), [(1, "ok"), (2, "ok")]);
}

#[test]
fn what_is_too_long_for_one_line() {
    let big = |i| format!("big{i:02}");
    let list = || Type::list(Type::text(1024), 64);
    let mut t = Test::new((0..80).fold(Manifest::from_json(DEMO).unwrap(), |m, i| m.value(&big(i), list())));
    t.connect();
    assert_eq!(evs(&t.ask(json!({"op": "subscribe", "id": 1}))), ["ok"]);
    for i in 0..80 {
        t.demo.store.put(t.id(&big(i)), vec!["x".repeat(1000); 60]).unwrap();
    }
    // Changes come in parts that follow each other, each value once.
    let parts = t.tick();
    assert_eq!(evs(&parts), ["delta", "delta"]);
    let rev = &parts[0]["rev"];
    assert_eq!((&parts[1]["base"], &parts[1]["rev"]), (rev, rev));
    assert_ne!(&parts[0]["base"], rev);
    assert_eq!(parts.iter().map(|p| p["set"].as_object().unwrap().len()).sum::<usize>(), 80);
    // A whole state can't, and the subscription goes on as if nobody had asked.
    t.demo.store.set(t.id("depth"), 0.9);
    for op in ["get_state", "subscribe"] {
        assert_eq!(answers(&t.ask(json!({"op": op, "id": 2}))), [(2, "too_large")]);
    }
    let next = t.run(SEC);
    assert_eq!((next.len(), &next[0].1["base"], &next[0].1["set"]), (1, rev, &json!({"depth": 0.9})));
}

#[test]
fn a_delta_waits_for_the_answer_and_for_the_last_delta() {
    let mut t = Test::active();
    t.ask(json!({"op": "subscribe", "id": 1, "maxHz": 60}));
    t.ask(call(2, "peek"));
    let (start, depth) = (t.now, t.id("depth"));
    t.demo.store.set(depth, 0.9);
    let lines = t.run(SEC);
    assert_eq!((lines.len(), lines[0].0 - start), (1, 250 * MS), "the command takes too long to wait for it");
    t.finish();
    // The Host is slow and doesn't take the first one: the changes after it are merged.
    for v in [0.1, 0.2, 0.3] {
        t.demo.store.set(depth, v);
        t.now += SEC;
        t.core.tick(t.now);
    }
    let lines = [t.out(), t.tick()].concat();
    assert_eq!(lines.iter().map(|l| &l["set"]["depth"]).collect::<Vec<_>>(), [0.1, 0.3]);
}

#[test]
fn too_many_events_and_logs_are_left_out_and_counted() {
    let mut t = Test::active();
    let flood = |t: &mut Test| {
        (0..60).for_each(|i| t.core.input(t.now, Input::Event(1, "rolled".into(), Value::object([("index", i as i64)]))));
        (0..30).for_each(|i| t.core.input(t.now, Input::Log(1, Level::Info, format!("line {i}"))));
    };
    let count = |lines: &[(u64, Json)], ev: &str| lines.iter().filter(|(_, l)| l["ev"] == ev).count();
    flood(&mut t);
    let start = t.now;
    let first = t.run(SEC / 2);
    assert_eq!((count(&first, "event"), count(&first, "log")), (50, 20));
    let report = &first.last().unwrap().1;
    assert_eq!((&report["level"], &report["code"]), (&json!("warn"), &json!("left_out")));
    assert!(report["msg"].as_str().unwrap().contains("10 events and 11 log lines"), "{report}");
    // Half a second later nothing is free yet, and the next report has to wait too.
    flood(&mut t);
    let second = t.run(SEC);
    assert_eq!((second.len(), second[0].0 - start), (1, SEC));
    assert!(second[0].1["msg"].as_str().unwrap().contains("60 events and 30 log lines"), "{second:?}");
    flood(&mut t);
    assert_eq!(count(&t.run(SEC), "event"), 50);
    // Nobody hears an instance that isn't let in.
    t.welcome("waiting");
    flood(&mut t);
    assert_eq!(t.run(SEC), []);
}

#[test]
fn a_stream_says_only_what_is_new() {
    let mut t = Test::active();
    let times = |lines: Vec<(u64, Json)>, name: &str| lines.iter().filter(|(_, l)| l["name"] == name).map(|(at, _)| *at).collect::<Vec<_>>();
    t.ask(json!({"op": "stream", "id": 1, "name": "playhead", "hz": 30}));
    t.ask(json!({"op": "stream", "id": 2, "name": "level", "hz": 30}));
    let start = t.now;
    let lines = t.run(7 * SEC);
    assert_eq!(times(lines.clone(), "level"), [start]);
    // An anchor that is still right is repeated, never later than after 2 s.
    let anchors = times(lines, "playhead");
    assert_eq!(anchors.len(), 4, "{anchors:?}");
    assert!(anchors.windows(2).all(|w| (1900 * MS..=2 * SEC).contains(&(w[1] - w[0]))), "{anchors:?}");
    // Another tempo and another level come with the next look.
    *t.demo.per_sec.lock().unwrap() = 3.0;
    *t.demo.level.lock().unwrap() = 0.5;
    assert_eq!(t.run(40 * MS).len(), 2);
    // While Live renders nothing comes, afterwards everything comes again.
    t.seat.info().offline = true;
    assert_eq!(t.run(SEC).iter().map(|(_, l)| &l["ev"]).collect::<Vec<_>>(), ["info"]);
    t.seat.info().offline = false;
    assert_eq!(t.run(40 * MS).iter().map(|(_, l)| &l["ev"]).collect::<Vec<_>>(), ["info", "stream", "stream"]);
    // A wrong number is reported once and not sent.
    *t.demo.per_sec.lock().unwrap() = f64::NAN;
    let lines = t.run(SEC);
    assert_eq!((lines.len(), &lines[0].1["ev"], &lines[0].1["level"]), (1, &json!("log"), &json!("error")));
}

#[test]
fn bins_have_the_length_of_the_manifest() {
    let mut t = Test::active();
    *t.demo.level.lock().unwrap() = 256.0;
    t.ask(json!({"op": "stream", "id": 1, "name": "scope", "hz": 30}));
    let lines = t.run(SEC);
    assert_eq!(lines.len(), 1);
    let sent = lines[0].1["v"].as_str().unwrap();
    assert_eq!((sent.len(), &sent[..4], &sent[340..]), (344, "gICA", "gA=="));
    *t.demo.level.lock().unwrap() = 255.0;
    let lines = t.run(SEC);
    assert_eq!((lines.len(), &lines[0].1["ev"], &lines[0].1["level"]), (1, &json!("log"), &json!("error")));
    assert_eq!(lines[0].1["msg"], "The stream scope is wrong: it has 256 points, but 255 came.");
}

#[test]
fn every_mistake_gets_its_code() {
    let mut t = Test::active();
    for (line, code) in [
        (r#"{"op": "set", "#, "bad_json"),
        ("[1, 2]", "bad_json"),
        (r#"{"op": "set", "instance": "one"}"#, "bad_args"),
        (r#"{"op": "dance", "id": 5, "instance": "one"}"#, "unknown_op"),
        (r#"{"op": "get_state", "id": 5, "instance": "two"}"#, "unknown_instance"),
        (r#"{"op": "get_state", "id": 5}"#, "unknown_instance"),
        (r#"{"op": "set", "id": 5, "instance": "one", "values": {"nothing": 1}}"#, "unknown_name"),
        (r#"{"op": "set", "id": 5, "instance": "one", "values": {"rolls": 1}}"#, "read_only"),
        (r#"{"op": "set", "id": 5, "instance": "one", "values": {}, "gesture": "wave"}"#, "bad_args"),
        (r#"{"op": "trigger", "id": 5, "instance": "one", "name": "fill"}"#, "unknown_name"),
        (r#"{"op": "hold", "id": 5, "instance": "one", "name": "fill", "on": true}"#, "bad_args"),
        (r#"{"op": "call", "id": 5, "instance": "one", "command": "dance"}"#, "unknown_name"),
        (r#"{"op": "stream", "id": 5, "instance": "one", "name": "depth"}"#, "unknown_name"),
    ] {
        t.core.line(t.now, line.as_bytes());
        let id = if line.contains(r#""id""#) { 5 } else { 0 };
        assert_eq!(answers(&t.out()), [(id, code)], "{line}");
    }
    let long = "x".repeat(65);
    assert_eq!(answers(&t.ask(json!({"op": "set_label", "id": 6, "label": long}))), [(6, "range")]);
    t.core.line_too_long();
    assert_eq!(answers(&t.out()), [(0, "too_large")]);
    assert_eq!(answers(&t.ask(json!({"op": "get_state", "id": 7}))), [(7, "ok")]);
}

#[test]
fn a_mistake_in_the_plugins_code_is_an_answer() {
    let mut t = Test::active();
    for (command, code) in [("boom", "panic"), ("capture", "x_bad_reply"), ("peek", "ok")] {
        t.ask(call(1, command));
        assert_eq!(answers(&t.finish()), [(1, code)]);
    }
    let depth_id = t.id("depth");
    t.demo.store.on_change(move |id, _| assert_ne!(id, depth_id, "as asked"));
    assert_eq!(answers(&t.ask(depth(2, 0.9, Json::Null))), [(2, "panic")]);
    assert_eq!(answers(&t.ask(hold(3, true))), [(3, "ok")]);
}

#[test]
fn goodbye_and_nothing_more() {
    let mut t = Test::active();
    t.ask(hold(1, true));
    t.core.input(t.now, Input::Leave(1));
    assert_eq!(t.out(), [json!({"ev": "bye", "instance": "one"})]);
    assert!(!t.fill_is_on() && t.core.is_empty());
    assert_eq!(answers(&t.ask(hold(2, true))), [(2, "unknown_instance")]);
    // Whoever never said hello says no goodbye.
    t.core.input(t.now, Input::Join(2, t.seat.clone()));
    t.core.input(t.now, Input::Leave(2));
    assert_eq!(t.run(SEC), []);
}

#[test]
fn a_beat_is_checked_and_limited_and_dropped_with_the_connection() {
    let mut t = Test::active();
    let set = |id: u64, values: Json, more: Json| json!({"op": "set", "id": id, "values": values, "beat": more["beat"], "gesture": more["gesture"]});
    let roll = |id: u64, beat: Json| json!({"op": "trigger", "id": id, "name": "roll", "beat": beat});
    for (msg, code) in [
        (roll(1, json!("bar")), "bad_args"),
        (set(1, json!({"depth": 0.9, "name": "x"}), json!({"beat": 4})), "bad_args"),
        (set(1, json!({"depth": 0.9}), json!({"beat": 4, "gesture": "begin"})), "bad_args"),
        (set(1, json!({"rolls": 3}), json!({"beat": 4})), "read_only"),
    ] {
        assert_eq!(answers(&t.ask(msg.clone())), [(1, code)], "{msg}");
    }
    let store = t.demo.store.clone();
    assert_eq!(store.take_timed(), None, "nothing of a refused request waits");

    let answer = t.ask(set(2, json!({"depth": 3, "slot": 2}), json!({"beat": 4.5})));
    assert_eq!((&answer[0]["values"], &answer[0]["text"]["depth"]), (&json!({"depth": 1, "slot": 2}), &json!("100 %")));
    assert_eq!((store.get(t.id("depth")), answer[0]["rev"].as_u64()), (0.5, Some(store.rev())), "accepted, not done");
    let first = store.take_timed().unwrap();
    assert_eq!((first.id, first.beat), (t.id("depth"), 4.5));
    assert!(store.act(&first));
    assert_eq!(store.get(t.id("depth")), 1.0);

    // One waits already.
    (3..66).for_each(|id| assert_eq!(answers(&t.ask(roll(id, json!(8)))), [(id, "ok")]));
    assert_eq!(answers(&t.ask(roll(66, json!(8)))), [(66, "busy")]);
    assert_eq!(answers(&t.ask(roll(67, Json::Null))), [(67, "ok")], "at once always fits");

    let kept = store.take_timed().unwrap();
    t.core.disconnected();
    assert!(!store.act(&kept), "the audio thread had it already");
    let left: Vec<_> = std::iter::from_fn(|| store.take_timed()).collect();
    assert!(left.len() == 63 && left.iter().all(|w| store.is_void(w)));
}
