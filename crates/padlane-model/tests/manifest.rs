use padlane_model::*;
use serde_json::{json, Value as Json};

const DEMO: &str = include_str!("../../../contract/demo.manifest.json");

fn problems(change: Json) -> Vec<String> {
    let mut m: Json = serde_json::from_str(DEMO).unwrap();
    for (k, v) in change.as_object().unwrap() {
        m[k] = v.clone();
    }
    Manifest::from_json(&m.to_string()).err().unwrap_or_default()
}

#[test]
fn accepts_the_demo_and_writes_it_again() {
    let m = Manifest::from_json(DEMO).unwrap();
    assert_eq!(m.validate(), Ok(()));
    let again: Json = serde_json::from_str(&m.to_json()).unwrap();
    assert_eq!(again, serde_json::from_str::<Json>(DEMO).unwrap());
    assert_eq!(Manifest::from_json(&m.to_json()).unwrap().sha(), m.sha());
    assert_eq!(m.sha().len(), 64);
}

#[test]
fn builder_gives_the_same_json() {
    let int = |a, b| Type::int(a, b);
    let m = Manifest::new("org.example.demo", "Link Demo", "0.1.0", Class::Effect)
        .vendor("Example")
        .value("engage", Type::Bool.value().default(false).automate().dont_save().label("Engage"))
        .value("depth", Type::number(0.0, 1.0).unit("%").value().default(0.5).automate().label("Depth"))
        .value("swing", Type::number(50.0, 75.0).step(0.5).unit("%").value().default(50).automate().label("Swing"))
        .value("rate", Type::choice(["1/4", "1/8", "1/16", "1/32"]).value().default("1/8").automate().label("Rate"))
        .value("slot", int(0, 7).value().default(0).automate().label("Slot"))
        .value("name", Type::text(16).value().label("Name"))
        .value("tint", Type::Color.value().default("#3366FF"))
        .value("pattern", Type::list(int(-1, 15), 16).value().read_only().doc("Slice per step, -1 = empty. Changed with paint."))
        .value("rolls", int(0, 1_000_000).value().read_only().dont_save())
        .value("frozen", Type::Bool.value().read_only())
        .value("loop", Type::wave(1024, 1).value().doc("The captured bar"))
        .trigger("roll", Press::new().label("Roll").automate().doc("Rolls new steps"))
        .hold("fill", Press::new().label("Fill").automate().doc("Plays the fill while held"))
        .command(
            "paint",
            Command::new(CommandClass::Edit)
                .arg("steps", Type::list(int(0, 15), 16).required())
                .arg("slice", int(-1, 15).required())
                .reply("changed", Type::any_int())
                .doc("Writes one slice to several steps"),
        )
        .command("freeze", Command::new(CommandClass::Play).arg("on", Type::Bool.required()).doc("Keeps the current pattern"))
        .command("peek", Command::new(CommandClass::Read).reply("rolls", Type::any_int()))
        .command("boom", Command::new(CommandClass::Read).doc("Panics, for tests"))
        .command("capture", Command::new(CommandClass::Play).doc("Fills the wave"))
        .event("rolled", Event::new().field("index", Type::any_int()))
        .stream("level", Stream::new(Type::number(0.0, 4.0)))
        .stream("playhead", Stream::anchor(Unit::Beats).field("slot", Type::any_int()).field("pass", Type::any_int()))
        .stream("spectrum", Stream::bins(256, -90.0, 0.0).unit("dB"))
        .stream("scope", Stream::bins(256, -1.0, 1.0));
    assert_eq!(m.validate(), Ok(()));
    assert_eq!(serde_json::from_str::<Json>(&m.to_json()).unwrap(), serde_json::from_str::<Json>(DEMO).unwrap());
}

#[test]
fn names_keep_the_order_of_the_author() {
    let m = ["b", "a", "c"].iter().fold(Manifest::new("org.example.order", "Order", "1.0.0", Class::Effect), |m, n| m.value(n, Type::Bool));
    let names = |m: &Manifest| m.values.iter().map(|v| v.0.clone()).collect::<Vec<_>>();
    let sent = m.to_json();
    let at = ["b", "a", "c"].map(|n| sent.find(&format!("\"{n}\":")).unwrap());
    assert!(at.is_sorted(), "{sent}");
    let read = Manifest::from_json(&sent).unwrap();
    assert_eq!((names(&read), read.sha()), (names(&m), m.sha()));
}

/// Each change breaks one rule; the problem must name the place.
#[test]
fn refuses_broken_manifests() {
    let nested = json!({"type": "list", "maxLen": 2, "of": {"type": "list", "maxLen": 2, "of": {"type": "list", "maxLen": 2, "of": {"type": "bool"}}}});
    let many: serde_json::Map<String, Json> = (0..513).map(|i| (format!("a{i}"), json!({"type": "bool"}))).collect();
    let cases = [
        // the list in contract/check.py
        (json!({"kind": "org.Example.demo"}), "kind"),
        (json!({"manifest": 2}), "manifest"),
        (json!({"extra": 1}), "extra"),
        (json!({"values": {"a": {"type": "number"}}}), "values.a.min"),
        (json!({"values": {"a.b": {"type": "bool"}}}), "values.a.b"),
        (json!({"values": {"a": {"type": "list", "of": {"type": "bool"}, "maxLen": 4, "automate": true}}}), "values.a.automate"),
        (json!({"values": {"a": {"type": "bool", "automate": true, "readOnly": true}}}), "values.a"),
        (json!({"values": {"a": {"type": "choice"}}}), "values.a.options"),
        (json!({"commands": {"a": {}}}), "commands.a.class"),
        (json!({"streams": {"a": {"type": "anchor"}}}), "streams.a.unit"),
        (json!({"commands": {"a": {"class": "read", "args": {"w": {"type": "wave"}}}}}), "commands.a.args.w"),
        (json!({"values": {"a": {"type": "wave", "columns": 8, "channels": 3}}}), "values.a.channels"),
        // what a schema can't say
        (json!({"values": {"fill": {"type": "bool"}}}), "holds.fill"),
        (json!({"values": {"track": {"type": "bool"}}}), "values.track"),
        (json!({"values": {"a": nested}}), "values.a.of.of.of"),
        (json!({"values": {"a": {"type": "int", "min": 0, "max": 3, "default": 4}}}), "values.a.default"),
        (json!({"values": {"a": {"type": "choice", "options": ["x"], "default": "y"}}}), "values.a.default"),
        (json!({"values": {"a": {"type": "int", "min": 0.5, "max": 3}}}), "values.a.min"),
        (json!({"values": {"a": {"type": "number", "min": 3, "max": 1}}}), "values.a"),
        (json!({"values": {"a": {"type": "number", "min": 0, "max": 1, "curve": "log"}}}), "values.a.curve"),
        (json!({"values": {"a": {"type": "number", "min": 0, "max": 1, "step": 0}}}), "values.a.step"),
        (json!({"values": {"a": {"type": "choice", "options": ["x", "x"]}}}), "values.a.options[1]"),
        (json!({"values": {"a": {"type": "text", "maxLen": 1025}}}), "values.a.maxLen"),
        (json!({"streams": {"a": {"type": "bool", "hz": 61}}}), "streams.a.hz"),
        (json!({"streams": {"a": {"type": "bins", "min": 0, "max": 1}}}), "streams.a.len"),
        (json!({"streams": {"a": {"type": "bins", "len": 1025, "min": 0, "max": 1}}}), "streams.a.len"),
        (json!({"streams": {"a": {"type": "bins", "len": 8, "min": 1, "max": 1}}}), "streams.a"),
        (json!({"streams": {"a": {"type": "bins", "len": 8, "min": 1}}}), "streams.a"),
        (json!({"values": {"a": {"type": "bins", "len": 8, "min": 0, "max": 1}}}), "values.a.type"),
        (json!({"values": many}), "values"),
        (json!({"version": "1.0"}), "version"),
        (json!({"kind": "demo"}), "kind"),
    ];
    for (change, at) in cases {
        let found = problems(change.clone());
        assert!(found.iter().any(|p| p.starts_with(&format!("{at}: "))), "{at}: {found:?}");
        assert!(found.iter().all(|p| p.ends_with('.')), "{found:?}");
    }
    let all = problems(json!({"manifest": 2, "class": "synth", "values": {"a": {"type": "x"}, "B": {"type": "bool"}}}));
    assert_eq!(all.len(), 4, "{all:?}");
}

#[test]
fn a_name_used_twice_in_the_builder_is_found() {
    let m = Manifest::new("org.example.x", "X", "1.0.0", Class::Effect).value("a", Type::Bool).value("a", Type::Color);
    assert_eq!(m.validate(), Err(vec!["values.a: this name is used twice.".into()]));
}

#[test]
fn arguments_are_checked() {
    let m = Manifest::from_json(DEMO).unwrap();
    let paint = |args: Json| m.find_command("paint").unwrap().check_args(&Value::from_json(&args)).map_err(|e| e.code);
    assert_eq!(paint(json!({"steps": [0, 4], "slice": 3})).unwrap()["slice"], Value::Int(3));
    assert_eq!(paint(json!({"steps": [99], "slice": 1})), Err(Code::Range));
    assert_eq!(paint(json!({"slice": 1})), Err(Code::BadArgs));
    assert_eq!(paint(json!({"steps": [], "slice": 1, "more": 1})), Err(Code::BadArgs));
}

#[test]
fn two_names_with_the_same_parameter_id_are_found() {
    assert_eq!(param_id("a"), 0xe40c_292c & 0x7fff_ffff, "FNV-1a as published");
    let m = |automate: bool| {
        let v = Type::Bool.value();
        let press = Press::new().automate();
        Manifest::new("org.example.x", "X", "1.0.0", Class::Effect).value("zvrcyw", if automate { v.automate() } else { v }).trigger("fkmezp", press)
    };
    let why = "fkmezp: zvrcyw would get the same parameter id in Live. Rename one of them.";
    assert_eq!(m(true).validate(), Err(vec![why.into()]));
    assert_eq!(m(false).validate(), Ok(()), "only parameters have an id");
}

#[test]
fn answers_and_events_are_checked() {
    let m = Manifest::from_json(DEMO).unwrap();
    let code = |r: Result<Value, PluginError>| r.map_err(|e| e.code);
    let paint = m.find_command("paint").unwrap();
    let changed = Value::object([("changed", 3)]);
    assert_eq!(code(paint.check_reply(&changed)), Ok(changed));
    assert_eq!(code(paint.check_reply(&Value::Null)), Ok(Value::from_json(&json!({}))), "no data");
    assert_eq!(code(paint.check_reply(&Value::object([("changed", "three")]))), Err(Code::BadArgs));
    assert_eq!(code(paint.check_reply(&Value::object([("painted", 3)]))), Err(Code::BadArgs));
    assert_eq!(code(paint.check_reply(&Value::from_json(&json!(3)))), Err(Code::BadArgs));
    let rolled = m.find_event("rolled").unwrap();
    assert!(rolled.check(&Value::object([("index", 1)])).is_ok());
    assert_eq!(code(rolled.check(&Value::object([("index", "one")]))), Err(Code::BadArgs));
    assert_eq!(code(rolled.check(&Value::object([("nope", 1)]))), Err(Code::BadArgs));
}

#[test]
fn a_plugin_sends_only_numbers_and_anchors() {
    let with = |ty: Type| Manifest::new("org.example.a", "A", "1.0.0", Class::Effect).stream("meter", Stream::new(ty)).validate();
    assert_eq!(with(Type::number(0.0, 1.0)), Ok(()));
    for ty in [Type::Bool, Type::int(0, 3), Type::list(Type::number(0.0, 1.0), 4)] {
        let why = with(ty).unwrap_err();
        assert_eq!(why, ["streams.meter: a plugin can send only numbers, anchors and bins. Use Type::number(..), Stream::anchor(..) or Stream::bins(..)."]);
    }
}
