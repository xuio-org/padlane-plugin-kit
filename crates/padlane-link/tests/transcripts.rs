//! Every transcript of the contract with a part for the plugin, all at the same time, each with its own socket.
use padlane_link::transcript::{is_for_plugin, play, FakeHost, Stage};
use padlane_link::{now_ns, Anchor, Endpoint, Instance, Link, Next, Sample, Sender, Track};
use padlane_model::{Manifest, PluginError, Store, Value, Wave};
use serde_json::Value as Json;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const MANIFEST: &str = include_str!("../../../contract/demo.manifest.json");

/// The demo plugin of the contract, section 10, without a host application.
struct Demo {
    store: Arc<Store>,
    sender: Mutex<Option<Sender>>,
    /// playing, bpm, beats, since when
    transport: Mutex<(bool, f64, f64, u64)>,
    gone: AtomicBool,
}

impl Demo {
    fn new(saved: Option<&str>) -> Arc<Self> {
        let store = Store::new(Manifest::from_json(MANIFEST).unwrap()).unwrap();
        store.put(store.id("pattern").unwrap(), vec![-1i64; 16]).unwrap();
        if let Some(saved) = saved {
            store.load(saved).unwrap();
        }
        let demo = Arc::new(Demo { store, sender: Mutex::default(), transport: Mutex::new((false, 120.0, 0.0, 0)), gone: AtomicBool::new(false) });
        let d = demo.clone();
        std::thread::spawn(move || {
            let (roll, rolls) = (d.store.id("roll").unwrap(), d.store.id("rolls").unwrap());
            let mut waiting = Vec::new();
            let mut before = 0.0;
            while !d.gone.load(SeqCst) {
                // Every 5 ms is enough here. The exact sample is the business of the plugin's shell.
                waiting.extend(std::iter::from_fn(|| d.store.take_timed()));
                let (running, beats, _) = d.song();
                let back = beats < before - 1.0;
                before = beats;
                waiting.retain(|w| {
                    let stays = running && !back && w.beat > beats && !d.store.is_void(w);
                    if !stays && d.store.act(w) && w.id == roll {
                        d.store.trigger(roll);
                    }
                    stays
                });
                for _ in 0..d.store.take_triggers(roll) {
                    let n = d.store.get(rolls) + 1.0;
                    d.store.set(rolls, n);
                    let sender = d.sender.lock().unwrap().clone();
                    sender.unwrap().event("rolled", Value::object([("index", n as i64)])).unwrap();
                }
                std::thread::sleep(Duration::from_millis(5));
            }
        });
        demo
    }

    /// Is it playing, where is the song, and when was that?
    fn song(&self) -> (bool, f64, u64) {
        let (running, bpm, beats, since) = *self.transport.lock().unwrap();
        let now = now_ns();
        (running, beats + if running { bpm / 60.0 * now.saturating_sub(since) as f64 / 1e9 } else { 0.0 }, now)
    }
}

impl Endpoint for Demo {
    fn store(&self) -> &Arc<Store> {
        &self.store
    }

    fn joined(&self, sender: Sender) {
        *self.sender.lock().unwrap() = Some(sender);
    }

    fn command(&self, name: &str, args: &Value) -> Result<Value, PluginError> {
        let id = |name| self.store.id(name).unwrap();
        match name {
            "paint" => {
                let steps: Vec<usize> = args["steps"].as_list().unwrap().iter().map(|v| v.as_i64().unwrap() as usize).collect();
                if steps.is_empty() {
                    return Err(PluginError::own("empty", "There are no steps to paint."));
                }
                let mut changed = 0i64;
                self.store.update(id("pattern"), |v| {
                    let Value::List(list) = v else { return };
                    for s in steps {
                        changed += i64::from(list[s] != args["slice"]);
                        list[s] = args["slice"].clone();
                    }
                })?;
                Ok(Value::object([("changed", changed)]))
            }
            "peek" => Ok(Value::object([("rolls", self.store.get(id("rolls")) as i64)])),
            "capture" => self.store.put(id("loop"), Value::Wave(Wave::from_levels(4.0, 1, &[(-1.0, 1.0); 8]))).map(|_| Value::Null),
            _ => panic!("boom, as asked"),
        }
    }

    fn stream(&self, name: &str) -> Option<Sample> {
        if name == "level" {
            return Some(Sample::Value(Value::from(0.25)));
        }
        if name == "spectrum" || name == "scope" {
            return Some(Sample::Bins(vec![if name == "scope" { 128 } else { 0 }; 256]));
        }
        let (running, beats, at_ns) = self.song();
        let per_sec = if running { self.transport.lock().unwrap().1 / 60.0 } else { 0.0 };
        let (pos, pass) = (beats.rem_euclid(4.0), beats.div_euclid(4.0) as i64);
        let fields = |pass: i64| Value::object([("slot", self.store.get(self.store.id("slot").unwrap()) as i64), ("pass", pass)]);
        let next = (running && pos >= 3.0).then(|| Next { at_ns: at_ns + ((4.0 - pos) / per_sec * 1e9) as u64, pos: 0.0, fields: fields(pass + 1) });
        Some(Sample::Anchor(Anchor { pos, per_sec, at_ns, running, length: Some(4.0), fields: fields(pass), next }))
    }
}

struct Room {
    link: Link,
    here: HashMap<String, (Arc<Demo>, Instance)>,
}

impl Room {
    fn add(&mut self, who: &str, demo: Arc<Demo>, track: Option<&str>) {
        let track = track.map(|name| Track { name: Some(name.into()), index: Some(0), colour: Some(0xff0000) });
        let instance = self.link.join(demo.clone(), track, 48000.0, 512).unwrap();
        self.here.insert(who.into(), (demo, instance));
    }
}

impl Stage for Room {
    fn spawn(&mut self, who: &str, track: Option<&str>, label: Option<&str>) {
        let demo = Demo::new(None);
        demo.store.set_extra("label", label.into());
        self.add(who, demo, track);
    }
    fn remove(&mut self, who: &str) {
        self.here.remove(who).unwrap().0.gone.store(true, SeqCst);
    }
    fn duplicate(&mut self, of: &str, who: &str) {
        let demo = Demo::new(Some(&self.here[of].0.store.save()));
        self.add(who, demo, Some("Drums"));
    }
    fn param(&mut self, who: &str, name: &str, v: &Json) {
        let store = &self.here[who].0.store;
        let id = store.id(name).unwrap();
        let v = v.as_str().map_or_else(|| v.as_f64().unwrap(), |text| store.from_text(id, text).unwrap());
        if !store.is_trigger(id) {
            store.set_from_live(id, v);
        } else if v > 0.0 {
            store.trigger(id);
        }
    }
    fn offline(&mut self, who: &str, on: bool) {
        self.here[who].1.set_offline(on);
    }
    fn transport(&mut self, who: &str, playing: bool, bpm: f64, beats: f64) {
        *self.here[who].0.transport.lock().unwrap() = (playing, bpm, beats, now_ns());
    }
    fn value(&mut self, who: &str, name: &str) -> Json {
        let store = &self.here[who].0.store;
        store.value(store.id(name).unwrap()).to_json()
    }
}

#[test]
fn all_transcripts_for_plugins() {
    let folder = concat!(env!("CARGO_MANIFEST_DIR"), "/../../contract/transcripts");
    let files = std::fs::read_dir(folder).unwrap().map(|f| f.unwrap().path());
    let mine: Vec<_> = files.map(|f| (f.clone(), std::fs::read_to_string(f).unwrap())).filter(|(_, t)| is_for_plugin(t)).collect();
    assert_eq!(mine.len(), 20);
    let run = |text: &str| {
        let mut host = FakeHost::new().unwrap();
        let mut room = Room { link: Link::new(host.path()), here: HashMap::new() };
        let result = play(&mut host, text, MANIFEST, &mut room);
        room.here.values().for_each(|(demo, _)| demo.gone.store(true, SeqCst));
        result
    };
    let problems: Vec<String> = std::thread::scope(|s| {
        let all: Vec<_> = mine.iter().map(|(f, text)| (f, s.spawn(move || run(text)))).collect();
        all.into_iter().filter_map(|(f, t)| Some(format!("{}: {}", f.file_name()?.to_string_lossy(), t.join().unwrap().err()?))).collect()
    });
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}
