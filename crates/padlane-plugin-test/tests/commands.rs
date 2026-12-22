//! The commands of `plugin-test`: exit codes, `--json`, and what a mistake on the command line does.

mod common;

use std::path::PathBuf;
use std::process::Command;

use common::{broken, TOOL};
use padlane_plugin_test::{Audio, Signal};
use serde_json::Value;

/// Runs the tool. `words` are split at spaces; `@` stands for the test plugin.
fn run(words: &str) -> (i32, String, String) {
    let mut c = Command::new(TOOL);
    c.args(words.split(' ').map(|w| if w == "@" { broken().as_os_str() } else { w.as_ref() }));
    let out = c.output().unwrap();
    let text = |b: Vec<u8>| String::from_utf8(b).unwrap();
    (out.status.code().unwrap(), text(out.stdout), text(out.stderr))
}

/// The same with `--json`: exit code and answer.
fn json(words: &str) -> (i32, Value) {
    let (code, out, err) = run(&format!("{words} --json"));
    (code, serde_json::from_str(&out).unwrap_or_else(|e| panic!("{words}: {e}\n{out}\n{err}")))
}

fn file(name: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("commands");
    std::fs::create_dir_all(&dir).unwrap();
    dir.join(name)
}

#[test]
fn info_lists_the_parameters() {
    let (code, v) = json("info @ --class Delayed");
    assert_eq!((code, v["latency"].as_u64(), v["tail"].as_u64()), (0, Some(32), Some(32)));
    assert_eq!(v["parameters"][0]["name"], "Gain");
    assert_eq!(v["parameters"][3]["readOnly"], true);
    assert!(v["classes"].as_array().unwrap().len() > 20);
    assert!(run("info @").1.contains("Gain = 100 %"));
}

#[test]
fn render_null_and_onsets() {
    let (script, input, out, late) = (file("s.json"), file("in.wav"), file("out.wav"), file("late.wav"));
    Audio::signal(Signal::Noise, 48000.0, 48000).write(&input).unwrap();
    std::fs::write(&script, r#"{"beats": 2, "steps": [{"at": 1.01, "do": "trigger", "name": "Click"}]}"#).unwrap();
    let (script, input, out, late) = (script.display(), input.display(), out.display(), late.display());

    let (code, v) = json(&format!("render @ --in {input} --out {out} --block 77"));
    assert_eq!((code, v["samples"].as_u64()), (0, Some(48000)));
    assert!(v["speed"].as_f64().unwrap() > 1.0, "{v}");
    assert_eq!(json(&format!("null {input} {out}")).0, 0);
    assert_eq!(json(&format!("render @ --class Delayed --in {input} --out {late}")).0, 0);
    let (code, v) = json(&format!("null {input} {late}"));
    assert_eq!((code, v["first"]["sample"].as_u64()), (1, Some(0)));

    let (hit, bad) = (file("hit.wav"), file("bad.wav"));
    assert_eq!(run(&format!("render @ --script {script} --out {}", hit.display())).0, 0);
    let (code, v) = json(&format!("onsets {}", hit.display()));
    assert_eq!((code, &v["onsets"]), (0, &serde_json::json!([24240])));

    // NaN in the result is a failure.
    std::fs::write(file("nan.json"), r#"{"beats": 1, "steps": [{"at": 0.5, "do": "param", "name": "Gain", "value": 0}]}"#).unwrap();
    let (code, v) = json(&format!("render @ --class NaNParameter --script {} --in {input} --out {}", file("nan.json").display(), bad.display()));
    assert_eq!(code, 1, "{v}");
}

#[test]
fn compare_says_no_when_a_hit_moves() {
    let script = file("c.json");
    std::fs::write(&script, r#"{"beats": 2, "steps": [{"at": 1.01, "do": "trigger", "name": "Click"}]}"#).unwrap();
    let s = script.display();
    let (code, v) = json(&format!("compare @ --script {s} --null 0"));
    assert_eq!((code, v["results"].as_array().unwrap().len()), (0, 3), "{v}");
    assert_eq!(json(&format!("compare @ --class Late --script {s}")).0, 1);
    assert_eq!(json(&format!("compare @ --class Late --script {s} --blocks 128,128 --null 0")).0, 0);
    // Nothing to hear proves nothing.
    std::fs::write(file("empty.json"), r#"{"beats": 1}"#).unwrap();
    assert_eq!(json(&format!("compare @ --script {}", file("empty.json").display())).0, 1);
}

#[test]
fn endurance_writes_its_log() {
    let log = file("log.json");
    // Other programs may make a block late: that is not what is tested here.
    let (code, v) = json(&format!("endurance @ --seconds 2 --instances 4 --threads 2 --allow-late 1000 --log {}", log.display()));
    assert_eq!(code, 0, "{v}");
    let written: Value = serde_json::from_str(&std::fs::read_to_string(log).unwrap()).unwrap();
    assert_eq!(written["blocks"], v["blocks"]);
    // Two threads, 375 blocks per second each.
    assert!((1200..1700).contains(&v["blocks"].as_u64().unwrap()), "{v}");
}

#[test]
fn stage_exit_codes() {
    assert_eq!(json("stage @ --part state --part signals").0, 0);
    assert_eq!(json("stage @ --class Forgets --part state").0, 0);
    assert_eq!(json("stage @ --class Forgets --part state --strict").0, 1);
    let (code, v) = json("stage @ --class ForgetsAll --part state");
    assert_eq!((code, &v["parts"][0]["ok"]), (1, &Value::Bool(false)));
}

#[test]
fn a_mistake_is_said_and_gives_2() {
    for (words, says) in [
        ("stage @ --prat state", "--prat"),
        ("stage /nowhere.vst3", "Can't find"),
        ("info /tmp", ""),
        ("info @ --class Goood", "Goood"),
        ("render @ --in /nowhere.wav --out /tmp/x.wav", "nowhere.wav"),
        ("compare @ --blocks 64", "at least two"),
        ("endurance @ --seconds x", "needs a number"),
        ("juggle @", "juggle"),
        ("null", "missing"),
    ] {
        let (code, _, err) = run(words);
        assert!(code == 2 && err.contains(says) && !err.contains("panicked"), "{words}: {code} {err}");
    }
    let (code, out, _) = run("--help");
    assert!(code == 0 && out.contains("plugin-test stage"));
}
