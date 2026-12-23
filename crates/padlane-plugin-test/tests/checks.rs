//! Every check of the stage and endurance tests catches the fault it is there for, and lets a good plugin pass.
//!
//! The faults are the classes in `broken/plugin.rs`.

mod common;

use std::path::Path;
use std::time::Duration;

use common::{broken, demo, host, with, TOOL};
use padlane_plugin_test::stage::{self, Part, Stage, PARTS};
use padlane_plugin_test::{endurance, Script};

fn part(class: &str, name: &str, change: impl FnOnce(&mut Stage)) -> Part {
    let mut how = Stage { class: Some(class.into()), parts: vec![name.into()], ..Stage::new(TOOL) };
    change(&mut how);
    let mut all = stage::run(broken(), &how).unwrap();
    assert_eq!(all.len(), 1);
    all.remove(0)
}

/// The part must fail for this class, and say why with these words. With the good plugin it must pass.
#[track_caller]
fn caught(class: &str, name: &str, words: &str) {
    let p = part(class, name, |s| s.timeout = Duration::from_secs(30));
    assert!(p.problems.iter().any(|x| x.contains(words)), "{class} in {name}: {p:?}");
}

/// The part must pass for this class with a note, and fail with `--strict`.
#[track_caller]
fn noted(class: &str, name: &str, words: &str) {
    let p = part(class, name, |_| ());
    assert!(p.passed() && p.notes.iter().any(|x| x.contains(words)), "{class} in {name}: {p:?}");
    let p = part(class, name, |s| s.strict = true);
    assert!(p.problems.iter().any(|x| x.contains(words)), "{class} in {name}, strict: {p:?}");
}

#[test]
fn a_good_plugin_passes_everything() {
    for class in ["Good", "Halves"] {
        let how = Stage { class: Some(class.into()), strict: true, ..Stage::new(TOOL) };
        let all = stage::run(broken(), &how).unwrap();
        assert_eq!(all.iter().map(|p| p.name.as_str()).collect::<Vec<_>>(), PARTS.map(|p| p.0));
        for p in all {
            assert!(p.passed() && !p.facts.is_empty(), "{class}: {p:?}");
        }
    }
}

#[test]
fn a_scan_that_starts_a_thread_or_connects() {
    caught("ScanThread", "scan", "started 1 thread.");
    caught("ScanSocket", "scan", "opened a connection");
}

#[test]
fn what_is_left_behind_after_unloading() {
    caught("LeaksThreads", "reload", "45 threads left behind");
    caught("LeaksFiles", "reload", "45 file or connections left open");
}

#[test]
fn a_slow_goodbye_is_a_note() {
    noted("LeavesSlowly", "reload", "the DAW stands still");
}

#[test]
fn a_crash_is_a_report() {
    caught("Crashes", "blocks-48000", "signal 11). It was at: blocks of 4095");
    caught("Panics", "parameters", "the gain is zero");
}

#[test]
fn a_plugin_that_hangs_is_stopped() {
    let p = part("Hangs", "blocks-48000", |s| s.timeout = Duration::from_secs(3));
    assert!(p.problems[0].contains("no end after 3 s. It was at: blocks of 3001"), "{p:?}");
}

#[test]
fn blocks_that_are_not_filled_right() {
    caught("Unwritten", "blocks-48000", "unwritten");
    caught("Overrun", "blocks-48000", "wrote behind the end");
    caught("Refuses", "blocks-48000", "answered with the error");
}

#[test]
fn blocks_that_take_too_long() {
    caught("Slow", "blocks-48000", "of computing. Allowed are 1.00 ms");
    caught("Waits", "blocks-48000", "Something in process() waits");
}

#[test]
fn numbers_that_are_none() {
    caught("NaNStays", "signals", "doesn't get well again");
    noted("NaNPasses", "signals", "When NaN comes in");
    caught("NaNParameter", "parameters", "NaN or infinity in the output");
}

#[test]
fn a_state_that_does_not_come_back() {
    caught("ForgetsAll", "state", "no parameter came back");
    caught("WrongState", "state", "\"Gain\" is");
    noted("Forgets", "state", "back at their default: Metronome");
}

#[test]
fn a_state_that_has_to_be_saved_again_at_once() {
    noted("AsksToSave", "state", "something to save");
}

#[test]
fn a_host_that_comes_and_goes() {
    caught("AsksHost", "host", "Something in process() waits");
    caught("LeaksThreads", "host", "1 thread left behind");
    let never = part("Good", "host", |_| ());
    assert!(never.passed() && never.facts[0].starts_with("Never connects"), "{never:?}");
    let how = Stage { parts: vec!["host".into()], strict: true, ..Stage::new(TOOL) };
    let demo = stage::run(demo(), &how).unwrap().remove(0);
    assert!(demo.passed() && demo.facts[0].starts_with("Connects") && demo.seconds < 8.0, "{demo:?}");
}

#[test]
fn what_is_sent_for_a_beat() {
    let how = Stage { parts: vec!["beats".into()], strict: true, ..Stage::new(TOOL) };
    let run = |plugin: &Path| stage::run(plugin, &how).unwrap().remove(0);
    let demo = run(&demo());
    assert!(demo.passed() && demo.facts[0] == "Blocks of 64: 8 changes of \"engage\", each on its sample", "{demo:?}");
    let click = run(&Path::new(TOOL).with_file_name("examples").join("libclick.dylib"));
    // Two of the eight are too close for `onsets` to tell them apart.
    let hits = [64, 128, 512].map(|size| format!("Blocks of {size}: 7 hits of \"click\", where Live's automation puts them"));
    assert!(click.passed() && click.facts == hits, "{click:?}");
    let never = run(broken());
    assert!(never.passed() && never.facts[0].starts_with("Never connects"), "{never:?}");
}

#[test]
fn an_unknown_part_or_class_is_an_error() {
    let how = Stage { parts: vec!["scann".into()], ..Stage::new(TOOL) };
    assert!(stage::run(broken(), &how).unwrap_err().to_string().contains("There is no part \"scann\""));
    assert!(!part("Goood", "scan", |_| ()).passed());
}

#[test]
fn endurance_finds_growing_memory_and_late_blocks() {
    let run = |class: &str| {
        let how = endurance::Endurance { class: Some(class.into()), instances: 2, seconds: 6.0, ..Default::default() };
        endurance::run(&host(), &how, |_| ()).unwrap()
    };
    let leaks = run("LeaksMemory");
    assert!(leaks.growth_mb > 50.0 && leaks.problems.iter().any(|p| p.contains("emory")), "{leaks:?}");
    let slow = run("Slow"); // 2 x 3 ms of work for blocks of 2.7 ms
    assert!(slow.log.last().unwrap().late > 100 && !slow.passed(), "{slow:?}");
    // Other programs can make a block late on a busy Mac, so only what the plugin does itself is checked here.
    let good = run("Good");
    assert!(good.growth_mb < 2.0 && good.blocks > 2000 && good.average_us < good.deadline_us / 4.0, "{good:?}");
}

#[test]
fn a_hit_that_lands_at_the_block_edge() {
    let script = Script::parse(r#"{"beats": 4, "steps": [{"at": 1.01, "do": "trigger", "name": "Click"}, {"at": 2.37, "do": "trigger", "name": "Click"}]}"#).unwrap();
    let compare = |class: &str| {
        let how = padlane_plugin_test::Render { script: Some(script.clone()), ..with(class) };
        host().compare_blocks(&how, None, &[64, 128, 512], 1, None).unwrap()
    };
    assert!(compare("Good").iter().all(|c| c.ok && c.hits == 2), "{:?}", compare("Good"));
    let late = compare("Late");
    assert!(late[0].ok && !late[2].ok, "{late:?}");
}
