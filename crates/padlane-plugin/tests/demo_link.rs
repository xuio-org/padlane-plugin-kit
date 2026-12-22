//! The built demo library finds Padlane Host by itself and does what it is told.
#![cfg(feature = "padlane")]
mod host;
use host::{build, target, Input, Library};
use padlane_link::transcript::FakeHost;
use serde_json::{json, Value as Json};
use std::path::Path;
use std::time::Duration;

/// The next line of this kind. Others are passed over, but no error is.
fn next(host: &mut FakeHost, ev: &str) -> Json {
    loop {
        let line = host.next(Duration::from_secs(5)).unwrap_or_else(|| panic!("no {ev} came"));
        if line["ev"] == ev {
            return line;
        }
        assert_ne!(line["ev"], "error", "{line}");
    }
}

#[test]
fn the_built_demo_connects_and_obeys() {
    let example = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/demo");
    let path = build(&example, &target(), "demo");
    let mut host = FakeHost::new().unwrap();
    // The only test in this file, so nobody reads the environment at the same time.
    std::env::set_var("PADLANE_PLUGINS_SOCK", host.path());
    let library = Library::load(&path);
    let demo = library.create();
    demo.start(48_000.0, 512);

    let hello = next(&mut host, "hello");
    assert_eq!((&hello["kind"], &hello["duplicate"]), (&json!("org.example.demo"), &json!(false)));
    let who = &hello["instance"];
    host.send(&json!({"op": "welcome", "instance": who, "host": "test", "status": "active", "why": null})).unwrap();

    host.send(&json!({"op": "set", "id": 1, "instance": who, "values": {"depth": 0.75}})).unwrap();
    let ok = next(&mut host, "ok");
    assert_eq!((&ok["id"], &ok["values"]), (&json!(1), &json!({"depth": 0.75})));
    let (sound, _) = demo.block([&[0.5; 512]; 2], Input::default());
    assert_eq!(sound[0], [0.5; 512], "the sound passes through");
    assert_eq!(demo.value(demo.param("depth")), 0.75);

    let paint = json!({"op": "call", "id": 2, "instance": who, "command": "paint", "args": {"steps": [0, 4], "slice": 3}});
    host.send(&paint).unwrap();
    let ok = next(&mut host, "ok");
    assert_eq!((&ok["id"], &ok["data"]), (&json!(2), &json!({"changed": 2})));

    demo.stop();
    assert_eq!(&next(&mut host, "bye")["instance"], who);
}
