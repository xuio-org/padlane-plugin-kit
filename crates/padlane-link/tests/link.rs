//! The connection with real sockets, threads and time: what the transcripts and the tests of the core can't show.
use padlane_link::transcript::FakeHost;
use padlane_link::{Endpoint, Instance, Link, Status};
use padlane_model::{Manifest, PluginError, Store, Type, Value};
use serde_json::{json, Value as Json};
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::sync::Arc;
use std::time::{Duration, Instant};

const MANIFEST: &str = include_str!("../../../contract/demo.manifest.json");
const SOON: Duration = Duration::from_secs(4);

const fn ms(n: u64) -> Duration {
    Duration::from_millis(n)
}

struct Plug {
    store: Arc<Store>,
    /// The slow command is over.
    finished: AtomicBool,
}

impl Endpoint for Plug {
    fn store(&self) -> &Arc<Store> {
        &self.store
    }

    fn command(&self, _name: &str, _args: &Value) -> Result<Value, PluginError> {
        std::thread::sleep(ms(150));
        self.finished.store(true, SeqCst);
        Ok(Value::Null)
    }

    fn stream(&self, _name: &str) -> Option<padlane_link::Sample> {
        None
    }
}

impl Plug {
    fn new() -> Arc<Self> {
        Plug::with(Manifest::from_json(MANIFEST).unwrap())
    }

    fn with(manifest: Manifest) -> Arc<Self> {
        Arc::new(Plug { store: Store::new(manifest).unwrap(), finished: AtomicBool::new(false) })
    }

    fn fill_is_on(&self) -> bool {
        self.store.is_on(self.store.id("fill").unwrap())
    }
}

fn join(link: &Link, plug: &Arc<Plug>) -> Instance {
    link.join(plug.clone(), None, 48000.0, 512).unwrap()
}

fn next(host: &mut FakeHost) -> Json {
    host.next(SOON).expect("nothing came")
}

/// Takes the hello and lets the instance in.
fn let_in(host: &mut FakeHost, instance: &Instance) {
    let hello = next(host);
    assert_eq!((&hello["ev"], &hello["instance"], &hello["duplicate"]), (&json!("hello"), &json!(instance.id()), &json!(false)));
    host.send(&json!({"op": "welcome", "instance": instance.id(), "status": "active"})).unwrap();
    until("active", || instance.status() == Status::Active);
}

fn ask(host: &mut FakeHost, instance: &Instance, mut msg: Json) -> Json {
    msg["instance"] = json!(instance.id());
    msg["id"] = json!(1);
    host.send(&msg).unwrap();
    next(host)
}

fn press_fill(host: &mut FakeHost, instance: &Instance) {
    assert_eq!(ask(host, instance, json!({"op": "hold", "name": "fill", "on": true, "by": "finger"}))["ev"], "ok");
}

fn until(what: &str, done: impl Fn() -> bool) {
    let end = Instant::now() + SOON;
    while !done() {
        assert!(Instant::now() < end, "never {what}");
        std::thread::sleep(ms(1));
    }
}

/// Asks `times` times for the manifest and reads no answer.
fn dont_read(host: &mut FakeHost, instance: &Instance, times: usize) {
    let line = json!({"op": "manifest", "id": 1, "instance": instance.id()}).to_string();
    for _ in 0..times {
        if host.send_raw(line.as_bytes()).is_err() {
            return; // closed already
        }
    }
}

#[test]
fn a_host_that_reads_nothing_is_left_and_found_again() {
    let mut host = FakeHost::new().unwrap();
    let (link, plug) = (Link::new(host.path()), Plug::new());
    let instance = join(&link, &plug);
    let_in(&mut host, &instance);
    press_fill(&mut host, &instance);
    assert!(plug.fill_is_on());
    let manifest = plug.store.manifest().to_json().len();
    dont_read(&mut host, &instance, (9 << 20) / manifest);
    until("let go", || !plug.fill_is_on());
    until("off", || instance.status() == Status::Off);
    host.disconnect();
    let_in(&mut host, &instance);
}

#[test]
fn a_line_that_is_too_long_costs_only_itself() {
    let mut host = FakeHost::new().unwrap();
    let (link, plug) = (Link::new(host.path()), Plug::new());
    let instance = join(&link, &plug);
    let_in(&mut host, &instance);
    host.send_raw(&vec![b'x'; (1 << 20) + 1]).unwrap();
    assert_eq!(next(&mut host)["code"], "too_large");
    assert_eq!(ask(&mut host, &instance, json!({"op": "get_state"}))["values"]["depth"], 0.5);
}

#[test]
fn it_comes_back_slowly_after_failures_and_at_once_after_a_good_time() {
    let mut host = FakeHost::new().unwrap();
    let (link, plug) = (Link::new(host.path()), Plug::new());
    let instance = join(&link, &plug);
    assert!(host.accept(SOON));
    // The waits double: 100, 200, 400 ms.
    for wait in [100, 200, 400] {
        let start = Instant::now();
        host.disconnect();
        assert!(host.accept(SOON));
        let took = start.elapsed();
        assert!(took >= ms(wait - 5) && took < ms(wait * 2 + 300), "{took:?} instead of {wait} ms");
    }
    let_in(&mut host, &instance);
    std::thread::sleep(ms(2000)); // from here on it was a good one
    let start = Instant::now();
    host.disconnect();
    let_in(&mut host, &instance);
    assert!(start.elapsed() < ms(400), "{:?}", start.elapsed());
}

#[test]
fn two_links_know_nothing_of_each_other() {
    // Two plugins of one maker in one process: each has its own copy of this crate, here its own link.
    let mut hosts = [FakeHost::new().unwrap(), FakeHost::new().unwrap()];
    let (a, b) = (Plug::new(), Plug::new());
    let first = join(&Link::new(hosts[0].path()), &a);
    b.store.load(&a.store.save()).unwrap();
    let second = join(&Link::new(hosts[1].path()), &b);
    assert_eq!(first.id(), second.id());
    let_in(&mut hosts[0], &first);
    let_in(&mut hosts[1], &second);
    press_fill(&mut hosts[1], &second);
    assert!(b.fill_is_on() && !a.fill_is_on());
    drop(first);
    assert_eq!(next(&mut hosts[0])["ev"], "bye");
    assert!(b.fill_is_on());
    assert_eq!(ask(&mut hosts[1], &second, json!({"op": "get_state"}))["ev"], "ok");
}

#[test]
fn the_last_instance_takes_both_threads_with_it() {
    let mut host = FakeHost::new().unwrap();
    let (link, plug, other) = (Link::new(host.path()), Plug::new(), Plug::new());
    let instance = join(&link, &plug);
    let_in(&mut host, &instance);
    let second = join(&link, &other);
    let_in(&mut host, &second);
    drop(second);
    assert_eq!(next(&mut host)["ev"], "bye");
    // A command still runs: the plugin's code must not be unloaded under it.
    host.send(&json!({"op": "call", "id": 1, "instance": instance.id(), "command": "freeze", "args": {"on": true}})).unwrap();
    assert_eq!(ask(&mut host, &instance, json!({"op": "manifest"}))["ev"], "ok");
    drop(instance);
    assert!(plug.finished.load(SeqCst));
    assert_eq!(Arc::strong_count(&plug), 1, "a thread still has it");
    assert_eq!(next(&mut host)["ev"], "bye");
    // And the link can start again.
    let again = join(&link, &plug);
    let_in(&mut host, &again);
    // Now the Host reads nothing: the goodbye waits 100 ms for it and not longer.
    dont_read(&mut host, &again, 500);
    let start = Instant::now();
    drop(again);
    let took = start.elapsed();
    assert!(took >= ms(95) && took < ms(600), "{took:?}");
    assert_eq!(Arc::strong_count(&plug), 1);
}

#[test]
fn a_state_loaded_later_changes_the_label_and_not_the_id() {
    let mut host = FakeHost::new().unwrap();
    let (link, plug, other) = (Link::new(host.path()), Plug::new(), Plug::new());
    let instance = join(&link, &plug);
    let_in(&mut host, &instance);
    let id = instance.id();
    other.store.set_extra("instance", json!("6f0c3a52-0000-4000-8000-000000000001"));
    other.store.set_extra("label", json!("Bass"));
    plug.store.load(&other.store.save()).unwrap();
    instance.loaded();
    assert_eq!(next(&mut host), json!({"ev": "info", "instance": id, "label": "Bass"}));
    assert_eq!((instance.id(), plug.store.extra("instance")), (id.clone(), Some(json!(id))));
}

#[test]
fn a_panic_in_a_display_text_costs_only_the_text() {
    let mut host = FakeHost::new().unwrap();
    let (link, bad, good) = (Link::new(host.path()), Plug::new(), Plug::new());
    let one = join(&link, &bad);
    let_in(&mut host, &one);
    let two = join(&link, &good);
    let_in(&mut host, &two);
    let depth = bad.store.id("depth").unwrap();
    let text = bad.store.to_text(depth, 0.5);
    bad.store.set_format(depth, |_| panic!("on purpose"));
    assert_eq!(ask(&mut host, &one, json!({"op": "subscribe"}))["ev"], "ok");
    assert_eq!(bad.store.to_text(depth, 0.5), text);
    assert_eq!(ask(&mut host, &two, json!({"op": "subscribe"}))["ev"], "ok");
}

#[test]
fn nothing_more_is_answered_once_too_much_waits() {
    let mut host = FakeHost::new().unwrap();
    let big = |i| format!("big{i:02}");
    let list = || Type::list(Type::text(1024), 64).value();
    let plug = Plug::with((0..40).fold(Manifest::from_json(MANIFEST).unwrap(), |m, i| m.value(&big(i), list())));
    for i in 0..40 {
        plug.store.put(plug.store.id(&big(i)).unwrap(), vec!["x".repeat(1000); 60]).unwrap();
    }
    let depth = plug.store.id("depth").unwrap();
    plug.store.set(depth, 0.25);
    let link = Link::new(host.path());
    let instance = join(&link, &plug);
    let_in(&mut host, &instance);
    // One piece, so that the plugin reads all of it at once. Every state has more than 2 MB.
    let state = json!({"op": "get_state", "id": 1, "instance": instance.id()}).to_string();
    let set = json!({"op": "set", "id": 2, "instance": instance.id(), "values": {"depth": 0.75}}).to_string();
    host.send_raw([vec![state; 8], vec![set]].concat().join("\n").as_bytes()).unwrap();
    until("off", || instance.status() == Status::Off);
    assert_eq!(plug.store.get(depth), 0.25);
}
