//! `plugin-test run` with the demo plugin: it says hello for every instance, plays, and says goodbye.

mod common;

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use common::TOOL;
use serde_json::{json, Value};

/// The library of the demo plugin, without a bundle.
fn demo() -> PathBuf {
    let target = Path::new(env!("CARGO_TARGET_TMPDIR")).parent().unwrap();
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/demo/Cargo.toml");
    let done = Command::new(env!("CARGO")).args(["build", "--offline", "--manifest-path"]).arg(manifest).arg("--target-dir").arg(target).output().unwrap();
    assert!(done.status.success(), "{}", String::from_utf8_lossy(&done.stderr));
    target.join("debug/libdemo.dylib")
}

#[test]
fn it_keeps_two_instances_running_until_it_is_told_to_stop() {
    // Short, since the path of a socket has at most 103 bytes.
    let path = PathBuf::from(format!("/tmp/plugin-test-run-{}.sock", std::process::id()));
    let server = UnixListener::bind(&path).unwrap();
    let mut child = Command::new(TOOL)
        .arg("run")
        .arg(demo())
        .args(["--count", "2", "--for", "60"])
        .env("PADLANE_PLUGINS_SOCK", &path)
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let (mut to, _) = server.accept().unwrap();
    to.set_read_timeout(Some(Duration::from_secs(20))).unwrap();
    let mut lines = BufReader::new(to.try_clone().unwrap()).lines().map(|l| serde_json::from_str::<Value>(&l.unwrap()).unwrap());
    let mut next = |ev: &str| lines.find(|m| m["ev"] == ev).unwrap_or_else(|| panic!("no {ev}"));

    let hellos = [next("hello"), next("hello")];
    assert_eq!(hellos.each_ref().map(|h| h["track"]["name"].clone()), [json!("Track 1"), json!("Track 2")]);
    let who = &hellos[1]["instance"];
    assert_ne!(who, &hellos[0]["instance"]);
    writeln!(to, "{}", json!({"op": "welcome", "instance": who, "host": "test", "status": "active", "why": null})).unwrap();
    writeln!(to, "{}", json!({"op": "stream", "id": 1, "instance": who, "name": "playhead", "hz": 30})).unwrap();
    let anchor = loop {
        let v = next("stream")["v"].clone();
        if v["running"] == true {
            break v;
        }
    };
    assert_eq!(anchor["perSec"], 2.0, "120 beats per minute: {anchor}");

    // SAFETY: our own child, which nobody has waited for yet.
    assert_eq!(unsafe { libc::kill(child.id() as i32, libc::SIGINT) }, 0);
    let mut gone = [next("bye")["instance"].clone(), next("bye")["instance"].clone()];
    let mut all = hellos.map(|h| h["instance"].clone());
    gone.sort_by_key(|v| v.to_string());
    all.sort_by_key(|v| v.to_string());
    assert_eq!(gone, all);
    assert!(child.wait().unwrap().success());
    let _ = std::fs::remove_file(path);
}

#[test]
fn it_only_talks_to_the_real_host_if_asked() {
    let out = Command::new(TOOL).args(["run", "nothing.vst3"]).env_remove("PADLANE_PLUGINS_SOCK").output().unwrap();
    assert_eq!(out.status.code(), Some(2));
    let text = String::from_utf8(out.stderr).unwrap();
    assert!(text.contains("real Padlane Host") && text.contains("--real-host"), "{text}");
}
