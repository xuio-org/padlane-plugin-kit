use assert_no_alloc::{assert_no_alloc, AllocDisabler};
use padlane_model::*;
use serde_json::json;
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::SeqCst};
use std::sync::{Arc, Mutex};

#[global_allocator]
static ALLOC: AllocDisabler = AllocDisabler;

fn demo() -> Arc<Store> {
    Store::new(Manifest::from_json(include_str!("../../../contract/demo.manifest.json")).unwrap()).unwrap()
}

fn values(j: serde_json::Value) -> BTreeMap<String, Value> {
    Value::from_json(&j).as_object().unwrap().clone()
}

/// xorshift: enough chance for tests, the same every time.
struct Random(u64);
impl Random {
    fn below(&mut self, n: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 11) % n
    }
}

#[test]
fn starts_with_the_defaults() {
    let s = demo().state();
    let v: BTreeMap<_, _> = s.values.iter().map(|(k, v)| (k.as_str(), v.to_json())).collect();
    assert_eq!(json!(v), json!({"engage": false, "depth": 0.5, "swing": 50, "rate": "1/8", "slot": 0, "name": "", "tint": "#3366FF",
        "pattern": [], "rolls": 0, "frozen": false, "loop": null, "fill": false}));
    assert_eq!(json!(s.text), json!({"depth": "50 %", "swing": "50 %", "slot": "0", "rolls": "0"}));
}

#[test]
fn set_takes_all_or_nothing() {
    let s = demo();
    let took = s.set_many(&values(json!({"depth": 3, "swing": 61.3})), Gesture::Whole).unwrap();
    assert_eq!(took.values, values(json!({"depth": 1.0, "swing": 61.5})).into_iter().map(|(k, v)| (k, Value::Number(v.as_f64().unwrap()))).collect());
    assert_eq!(took.text["swing"], "61.5 %");
    let rev = s.rev();
    for (bad, code) in [
        (json!({"depth": 0.9, "rate": "1/64"}), Code::Range),
        (json!({"depth": "loud"}), Code::BadArgs),
        (json!({"slot": 1.5}), Code::BadArgs),
        (json!({"depth": 0.2, "rolls": 5}), Code::ReadOnly),
        (json!({"fill": true}), Code::ReadOnly),
        (json!({"roll": 1}), Code::ReadOnly),
        (json!({"loop": null}), Code::ReadOnly),
        (json!({"depth": 0.2, "nope": 1}), Code::UnknownName),
        (json!({"name": "longer than sixteen characters"}), Code::Range),
        (json!({"tint": "red"}), Code::Range),
    ] {
        assert_eq!(s.set_many(&values(bad.clone()), Gesture::Whole).unwrap_err().code, code, "{bad}");
    }
    assert_eq!(s.rev(), rev);
    s.set_many(&values(json!({"depth": 1})), Gesture::Whole).unwrap();
    assert_eq!(s.rev(), rev, "the same value again is no change");
}

#[test]
fn deltas_merge() {
    let s = demo();
    let mut c = Cursor::default();
    let first = s.snapshot(&mut c);
    assert_eq!(s.changes_since(&mut c), None);
    s.set(s.id("depth").unwrap(), 0.6);
    s.set(s.id("depth").unwrap(), 0.7);
    s.put(s.id("name").unwrap(), "Kick").unwrap();
    let d = s.changes_since(&mut c).unwrap();
    assert_eq!((d.base, d.rev), (first.rev, first.rev + 3));
    assert_eq!(d.set, BTreeMap::from([("depth".into(), Value::Number(0.7)), ("name".into(), "Kick".into())]));
    assert_eq!(d.text, BTreeMap::from([("depth".into(), "70 %".into())]));
    assert_eq!(s.changes_since(&mut c), None);
}

#[test]
fn a_hold_is_on_while_anybody_holds_it() {
    let s = demo();
    let fill = s.id("fill").unwrap();
    let on = |by, x| s.hold(fill, by, x).unwrap();
    on("a", true);
    on("a", true);
    s.hold_live(fill, true);
    on("b", true);
    on("a", false);
    on("nobody", false);
    assert!(s.is_on(fill));
    s.release_all_remote();
    assert!(s.is_on(fill), "Live still holds it");
    s.hold_live(fill, false);
    assert!(!s.is_on(fill));
    assert_eq!(s.rev(), 2, "on once, off once");
    assert_eq!(s.take_presses(fill), 2);
    on("a", true);
    on("a", false);
    assert_eq!((s.is_on(fill), s.take_presses(fill), s.take_presses(fill)), (false, 1, 0), "a short tap leaves a press");
    assert_eq!(s.hold(fill, &"x".repeat(65), true).unwrap_err().code, Code::Range);
}

#[test]
fn live_hears_about_gestures() {
    let s = demo();
    let depth = s.id("depth").unwrap();
    let set = |v: f64, g| s.set_many(&values(json!({"depth": v, "name": "x"})), g).unwrap();
    let edits = || s.take_live_edits().into_iter().map(|e| { assert_eq!(e.id, depth); e.edit }).collect::<Vec<_>>();
    use Edit::*;
    set(0.1, Gesture::Whole);
    assert_eq!(edits(), [Begin, Change(0.1), End]);
    set(0.2, Gesture::Begin);
    set(0.3, Gesture::Whole);
    set(0.4, Gesture::End);
    assert_eq!(edits(), [Begin, Change(0.2), Change(0.3), Change(0.4), End]);
    set(0.5, Gesture::Change);
    assert_eq!(s.open_gestures(), [depth]);
    s.end_gestures(&[depth]);
    s.end_gestures(&[depth]);
    assert_eq!(edits(), [Begin, Change(0.5), End]);
    s.set_from_live(depth, 0.9);
    assert_eq!(edits(), []);
}

#[test]
fn listeners_hear_who_changed_what() {
    let s = demo();
    let heard = Arc::new(Mutex::new(Vec::new()));
    let (h, weak) = (heard.clone(), Arc::downgrade(&s));
    s.on_change(move |id, origin| {
        let s = weak.upgrade().unwrap();
        h.lock().unwrap().push((s.name(id).to_string(), origin));
        // A listener may change something itself.
        if s.name(id) == "slot" {
            s.put(s.id("frozen").unwrap(), true).unwrap();
        }
    });
    let hear = |what: &[(&str, Origin)]| {
        s.tell();
        let got = std::mem::take(&mut *heard.lock().unwrap());
        assert_eq!(got.iter().map(|(n, o)| (n.as_str(), *o)).collect::<Vec<_>>(), what);
    };
    s.set_many(&values(json!({"depth": 0.1})), Gesture::Whole).unwrap();
    hear(&[("depth", Origin::Host)]);
    s.set_from_live(s.id("depth").unwrap(), 0.2);
    hear(&[("depth", Origin::Live)]);
    s.set(s.id("slot").unwrap(), 3.0);
    hear(&[("slot", Origin::Plugin), ("frozen", Origin::Plugin)]);
    s.load(r#"{"values": {"depth": 0.2, "slot": 3, "frozen": true, "name": "a"}}"#).unwrap();
    hear(&[("name", Origin::Load)]);
}

#[test]
fn update_is_one_step() {
    let s = demo();
    let pattern = s.id("pattern").unwrap();
    s.put(pattern, vec![0; 16]).unwrap();
    std::thread::scope(|t| {
        for me in 0..4 {
            let s = &s;
            t.spawn(move || {
                for _ in 0..500 {
                    s.update(pattern, |v| {
                        let Value::List(l) = v else { panic!() };
                        l[me] = Value::Int((l[me].as_i64().unwrap() + 1) % 16);
                    }).unwrap();
                }
            });
        }
    });
    assert_eq!(s.value(pattern).as_list().unwrap()[..5], [4, 4, 4, 4, 0].map(Value::Int));
    assert_eq!(s.put(pattern, vec![0; 17]).unwrap_err().code, Code::Range);
    let boom = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| s.update(pattern, |_| panic!("on purpose"))));
    assert!(boom.is_err());
    s.put(pattern, vec![1]).unwrap();
    assert_eq!(s.value(pattern), vec![1].into());
}

#[test]
fn saving_keeps_what_it_does_not_know() {
    let s = demo();
    s.set_many(&values(json!({"depth": 0.7, "engage": true, "name": "Kick"})), Gesture::Whole).unwrap();
    s.set_extra("instance", json!("abc"));
    let saved: serde_json::Value = serde_json::from_str(&s.save()).unwrap();
    assert_eq!((&saved["state"], &saved["instance"], &saved["values"]["depth"]), (&json!(1), &json!("abc"), &json!(0.7)));
    assert!(saved["values"].get("engage").is_none() && saved["values"].get("fill").is_none());

    // From a newer version: an unknown field, value and option, a longer text, a missing value.
    let newer = json!({"state": 2, "instance": "abc", "more": {"x": 1}, "values": {"depth": 0.2, "rate": "1/64", "warp": [1], "name": "longer than sixteen characters"}});
    let t = demo();
    t.put(t.id("slot").unwrap(), 5).unwrap();
    t.load(&newer.to_string()).unwrap();
    assert_eq!((t.state().values["rate"].clone(), t.state().values["slot"].clone()), ("1/8".into(), Value::Int(0)));
    let again: serde_json::Value = serde_json::from_str(&t.save()).unwrap();
    for (k, v) in newer["values"].as_object().unwrap() {
        assert_eq!(&again["values"][k], v);
    }
    assert_eq!((&again["more"], &again["state"]), (&newer["more"], &json!(2)));
    t.put(t.id("rate").unwrap(), "1/4").unwrap();
    assert_eq!(serde_json::from_str::<serde_json::Value>(&t.save()).unwrap()["values"]["rate"], "1/4");
    let before = t.save();
    for bad in ["", "[]", "{}", "{\"values\": 3}"] {
        assert_eq!(t.load(bad).unwrap_err().code, Code::BadJson);
    }
    assert_eq!(t.save(), before);
}

/// Older versions wrote the keys in alphabetical order.
#[test]
fn a_state_with_sorted_keys_still_loads() {
    let s = demo();
    s.load(r#"{"instance":"abc","state":1,"values":{"depth":0.7,"name":"Kick","slot":5,"warp":[1]}}"#).unwrap();
    let v = s.state().values;
    assert_eq!((&v["depth"], &v["name"], &v["slot"]), (&Value::Number(0.7), &"Kick".into(), &Value::Int(5)));
    let saved = s.save();
    s.load(&saved).unwrap();
    assert_eq!(s.save(), saved, "the same state always gives the same bytes");
}

#[test]
fn waves_go_through_json() {
    let s = demo();
    let wave = Wave::from_levels(4.0, 1, &[(-1.0, 1.0), (-0.5, 0.5)]);
    s.put(s.id("loop").unwrap(), wave.clone()).unwrap();
    let t = demo();
    t.load(&s.save()).unwrap();
    assert_eq!(t.value(t.id("loop").unwrap()), Value::Wave(wave));
    assert_eq!(s.put(s.id("loop").unwrap(), Wave { beats: 4.0, columns: 2, data: vec![0; 3] }).unwrap_err().code, Code::Range);
}

#[test]
fn normal_values_and_texts() {
    let s = Store::new(
        Manifest::new("org.example.x", "X", "1.0.0", Class::Effect)
            .value("freq", Type::number(20.0, 20000.0).unit("Hz").log())
            .value("mix", Type::number(0.0, 1.0).unit("%").step(0.1))
            .value("gain", Type::number(-60.0, 6.0))
            .value("rate", Type::choice(["1/4", "1/8", "1/16"]))
            .value("n", Type::int(1, 9))
            .value("on", Type::Bool),
    ).unwrap();
    let id = |n: &str| s.id(n).unwrap();
    assert!((s.from_normal(id("freq"), 0.5) - 632.4555).abs() < 0.001);
    assert_eq!(s.from_normal(id("rate"), 0.5), 1.0);
    assert_eq!(s.from_normal(id("mix"), 0.31), 0.3);
    s.set_format(id("gain"), |v| format!("{v:.1} dB"));
    for (name, v, text) in [("mix", 0.3, "30 %"), ("freq", 440.0, "440 Hz"), ("gain", -6.0, "-6.0 dB"), ("rate", 2.0, "1/16"), ("n", 3.0, "3"), ("on", 1.0, "On")] {
        assert_eq!(s.to_text(id(name), v), text);
        assert_eq!(s.from_text(id(name), text), Some(v));
    }
    assert_eq!(s.from_text(id("mix"), "abc"), None);
    let mut random = Random(7);
    for name in ["freq", "mix", "gain", "rate", "n", "on"] {
        for _ in 0..1000 {
            let v = s.from_normal(id(name), random.below(1_000_001) as f64 / 1e6);
            let back = s.from_normal(id(name), s.to_normal(id(name), v));
            assert!((v - back).abs() <= 1e-9 * v.abs().max(1.0), "{name} {v} {back}");
        }
    }
}

/// Whatever comes: a stored value fits its type, the answer shows what is stored, and an error changes nothing.
#[test]
fn random_sets_keep_the_rules() {
    let s = demo();
    let mut r = Random(42);
    let mut c = Cursor::default();
    let mut mirror = s.snapshot(&mut c).values;
    let names = ["engage", "depth", "swing", "rate", "slot", "name", "tint", "rolls", "nope", "fill"];
    let (mut good, mut bad) = (0, 0);
    for _ in 0..20_000 {
        let mut set = BTreeMap::new();
        for _ in 0..=r.below(2) {
            let v = match r.below(8) {
                0 => Value::Null,
                1 => Value::Bool(r.below(2) == 1),
                2 => Value::Int(r.below(200) as i64 - 100),
                3 | 4 => Value::Number(r.below(2_000_000) as f64 / 10_000.0 - 100.0),
                5 => Value::Text(["1/4", "1/32", "1/64", "#a0B1c2", "", "a text longer than sixteen"][r.below(6) as usize].into()),
                6 => Value::List(vec![Value::Int(1)]),
                _ => Value::Number(r.below(100) as f64 / 100.0),
            };
            set.insert(names[r.below(names.len() as u64) as usize].to_string(), v);
        }
        let before = s.state();
        match s.set_many(&set, Gesture::Whole) {
            Ok(took) => {
                good += 1;
                let now = s.state();
                assert!(took.values.iter().all(|(k, v)| now.values[k] == *v));
                for (name, def) in &s.manifest().values {
                    assert_eq!(def.ty.take(&now.values[name], Fit::Strict, name).as_ref(), Ok(&now.values[name]));
                }
            }
            Err(_) => {
                bad += 1;
                assert_eq!(s.state(), before);
            }
        }
        if r.below(3) == 0 {
            if let Some(d) = s.changes_since(&mut c) {
                mirror.extend(d.set);
            }
            assert_eq!(mirror, s.state().values);
        }
    }
    assert!(good > 1000 && bad > 1000, "{good} {bad}");
}

/// An audio-like thread that must not allocate against a control thread that does everything else.
#[test]
fn audio_against_control() {
    let s = demo();
    let id = |n: &str| s.id(n).unwrap();
    let (depth, slot, rolls, roll, fill) = (id("depth"), id("slot"), id("rolls"), id("roll"), id("fill"));
    let (pressed, held) = (AtomicU64::new(0), AtomicU64::new(0));
    let (stop, taken, seen) = (AtomicBool::new(false), AtomicU64::new(0), AtomicU64::new(0));
    std::thread::scope(|t| {
        t.spawn(|| {
            assert_no_alloc(|| {
                let mut n = 0u64;
                loop {
                    let last = stop.load(SeqCst);
                    n += 1;
                    let new = s.take_triggers(roll);
                    if new > 0 {
                        taken.fetch_add(new.into(), SeqCst);
                        s.set(rolls, s.get(rolls) + f64::from(new));
                    }
                    seen.fetch_add(s.take_presses(fill).into(), SeqCst);
                    let d = s.get(depth);
                    assert!((0.0..=1.0).contains(&d));
                    s.set_from_live(slot, s.from_normal(slot, (n % 97) as f64 / 96.0));
                    s.hold_live(fill, n % 5 == 0);
                    if last {
                        s.hold_live(fill, false);
                        break;
                    }
                }
            })
        });
        let mut r = Random(3);
        let mut c = Cursor::default();
        let mut mirror = s.snapshot(&mut c);
        let end = std::time::Instant::now() + std::time::Duration::from_millis(1500);
        while std::time::Instant::now() < end {
            match r.below(6) {
                0 => {
                    s.trigger(roll);
                    pressed.fetch_add(1, SeqCst);
                }
                1 => {
                    s.hold(fill, "a", true).unwrap();
                    s.hold(fill, "a", false).unwrap();
                    held.fetch_add(1, SeqCst);
                }
                2 => drop(s.set_many(&values(json!({"depth": r.below(100) as f64 / 50.0, "name": "x"})), Gesture::Whole).unwrap()),
                3 => drop(s.save()),
                4 => drop(s.take_live_edits()),
                _ => {
                    if let Some(d) = s.changes_since(&mut c) {
                        assert_eq!(d.base, mirror.rev);
                        assert!(d.rev > d.base);
                        mirror.rev = d.rev;
                        mirror.values.extend(d.set);
                    }
                }
            }
        }
        stop.store(true, SeqCst);
        // The last delta after both are quiet must bring the reader exactly to the state.
        while taken.load(SeqCst) != pressed.load(SeqCst) || s.is_on(fill) || seen.load(SeqCst) != held.load(SeqCst) {
            std::thread::yield_now();
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
        if let Some(d) = s.changes_since(&mut c) {
            mirror.values.extend(d.set);
        }
        assert_eq!(mirror.values, s.state().values);
        assert_eq!(s.get(rolls), pressed.load(SeqCst) as f64);
        assert!(pressed.load(SeqCst) > 100);
    });
}

#[test]
fn the_connection_is_woken_by_changes_on_the_control_side() {
    let s = demo();
    let woken = Arc::new(AtomicU64::new(0));
    let w = woken.clone();
    s.set_wake(Some(Arc::new(move || _ = w.fetch_add(1, SeqCst))));
    let told = |what: &str, change: &dyn Fn()| {
        let before = woken.load(SeqCst);
        change();
        assert!(woken.load(SeqCst) > before, "{what}");
    };
    let fill = s.id("fill").unwrap();
    told("set", &|| drop(s.set_many(&values(json!({"depth": 0.7})), Gesture::Whole).unwrap()));
    told("put", &|| _ = s.put(s.id("name").unwrap(), "x").unwrap());
    told("hold", &|| _ = s.hold(fill, "a", true).unwrap());
    told("release", &|| s.release_all_remote());
    let saved = s.save();
    told("load", &|| s.load(&saved).unwrap());
    let before = woken.load(SeqCst);
    s.set(s.id("depth").unwrap(), 0.2);
    assert_eq!(woken.load(SeqCst), before, "the audio thread never wakes anybody");
    s.set_wake(None);
    s.put(s.id("name").unwrap(), "y").unwrap();
    assert_eq!(woken.load(SeqCst), before);
}

#[test]
fn forgotten_presses_are_not_played_but_live_goes_on_holding() {
    let s = demo();
    let (roll, fill) = (s.id("roll").unwrap(), s.id("fill").unwrap());
    s.trigger(roll);
    s.hold_live(fill, true);
    s.hold(fill, "a", true).unwrap();
    s.release_all_remote();
    s.forget_presses();
    assert_eq!((s.take_triggers(roll), s.take_presses(fill), s.is_on(fill)), (0, 0, true));
    s.trigger(roll);
    assert_eq!(s.take_triggers(roll), 1);
}

#[test]
fn nothing_stays_held_however_the_threads_meet() {
    use std::sync::atomic::AtomicBool;
    let manifest = Manifest::new("org.example.race", "Race", "0.1.0", Class::Effect);
    let s = Store::new(manifest.hold("grip", Press::new())).unwrap();
    let (grip, over) = (s.id("grip").unwrap(), AtomicBool::new(false));
    // The other thread may be between pressing and counting it.
    let is_off = || (0..1_000_000).any(|_| !s.is_on(grip));
    std::thread::scope(|scope| {
        // The audio thread: does everything as soon as it sees it.
        scope.spawn(|| {
            while !over.load(SeqCst) {
                while let Some(t) = s.take_timed() {
                    s.act(&t);
                }
            }
        });
        for i in 0..40_000 {
            let by = ["a", "b", "c"][i % 3];
            // Full is an answer too.
            let _ = s.hold_at(grip, by, i % 7 != 0, 1.0);
            if i % 5 == 0 {
                s.hold(grip, by, i % 2 == 0).unwrap();
            }
            if i % 1000 == 999 {
                s.release_all_remote();
                assert!(is_off(), "round {i}: everybody let go, and what waited is void");
            } else if i % 1000 == 500 {
                for by in ["a", "b", "c"] {
                    s.hold(grip, by, false).unwrap();
                }
                assert!(is_off(), "round {i}: each one let go");
            }
        }
        over.store(true, SeqCst);
    });
    while let Some(t) = s.take_timed() {
        s.forget(&t);
    }
    // Every place is free again.
    for _ in 0..MAX_TIMED {
        s.hold_at(grip, "d", true, 1.0).unwrap();
    }
    assert!(s.hold_at(grip, "d", true, 1.0).is_err());
}
