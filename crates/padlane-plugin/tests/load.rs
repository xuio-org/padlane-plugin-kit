//! Builds the example, loads the library and drives it as a DAW does.
mod host;
use host::{build, target, Input, Library};
use std::path::{Path, PathBuf};
use std::process::Command;
use vst3::Steinberg::kResultOk;

#[test]
fn a_built_plugin_loads_plays_and_keeps_its_state() {
    let example = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/gain");
    let library = Library::load(&build(&example, &target(), "gain"));
    let classes = library.classes();
    assert_eq!(classes.len(), 1, "one class: component and controller are the same object");

    let first = library.create();
    let gain = first.param("gain");
    assert_eq!(first.value(gain), 1.0);
    first.start(48_000.0, 512);
    let ones = [1.0; 512];
    let (sound, _) = first.block([&ones; 2], Input::default());
    assert_eq!(sound[0], ones);
    first.block([&ones; 2], Input { points: vec![(gain, 0, 0.25)], ..Input::default() });
    let (sound, _) = first.block([&ones; 2], Input::default());
    assert_eq!(sound, [vec![0.25; 512], vec![0.25; 512]]);
    assert_eq!(first.value(gain), 0.25);

    let state = first.save();
    first.stop();
    drop(first);

    let second = library.create();
    assert_eq!(second.restore(state.clone()), kResultOk);
    assert_eq!(second.value(gain), 0.25);
    second.start(44_100.0, 64);
    let (sound, _) = second.block([&ones[..64]; 2], Input::default());
    assert_eq!(sound[1], [0.25; 64]);

    // A broken state is refused and changes nothing.
    assert_ne!(second.restore(state[..state.len() / 2].to_vec()), kResultOk);
    assert_eq!(second.value(gain), 0.25);
}

/// The way of an author: copy the template, set the path of the kit, test, build, load.
#[test]
fn the_template_builds_in_another_folder_and_plays() {
    let kit = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..").canonicalize().unwrap();
    let copy = std::env::temp_dir().join(format!("padlane kit template {}", std::process::id()));
    std::fs::create_dir_all(copy.join("src")).unwrap();
    for file in ["Cargo.toml", "build.sh", "src/lib.rs"] {
        std::fs::copy(kit.join("templates/plugin").join(file), copy.join(file)).unwrap();
    }
    let project = std::fs::read_to_string(copy.join("Cargo.toml")).unwrap();
    let path = kit.join("crates/padlane-plugin");
    let moved = project.replace("../../crates/padlane-plugin", path.to_str().unwrap());
    assert_ne!(project, moved);
    std::fs::write(copy.join("Cargo.toml"), moved).unwrap();

    // Its own folder, kept between runs, so that only the first one is slow.
    let built = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("template");
    let run = |program: &str, args: &[&str]| {
        let done = Command::new(program).args(args).current_dir(&copy).env("CARGO_TARGET_DIR", &built).output().unwrap();
        assert!(done.status.success(), "{program}: {}{}", String::from_utf8_lossy(&done.stdout), String::from_utf8_lossy(&done.stderr));
    };
    run(env!("CARGO"), &["test", "--offline"]);
    run("./build.sh", &["--offline"]);

    let library = Library::load(&built.join("bundle/My Gain.vst3/Contents/MacOS/My Gain"));
    let plugin = library.create();
    let (gain, duck, mute) = (plugin.param("gain"), plugin.param("duck"), plugin.param("mute"));
    plugin.start(48_000.0, 480);
    let ones = [1.0; 480];
    let play = |points: &[(u32, i32, f64)]| plugin.block([&ones; 2], Input { points: points.to_vec(), ..Input::default() }).0;

    play(&[(gain, 0, 0.5)]);
    assert_eq!(play(&[])[0], [0.5; 480]);
    // Muted from sample 100 on: silent after the fade of 5 ms, and until it is let go.
    let sound = play(&[(mute, 100, 1.0)]);
    assert_eq!((sound[0][99], sound[1][345]), (0.5, 0.0));
    assert_eq!(play(&[])[0], [0.0; 480]);
    play(&[(mute, 0, 0.0)]);
    assert_eq!(play(&[])[0], [0.5; 480]);
    // Ducked at sample 200, back after 250 ms.
    let sound = play(&[(duck, 200, 1.0), (duck, 201, 0.0)]);
    assert!(sound[0][199] == 0.5 && sound[0][200] < 0.001 && sound[0][479] > sound[0][200]);
    (0..25).for_each(|_| drop(play(&[])));
    assert_eq!(play(&[])[0], [0.5; 480]);

    std::fs::remove_dir_all(&copy).unwrap();
}

/// `build.sh --install` puts only this plugin into the Trash, not another one whose file has the same name.
#[test]
fn installing_replaces_only_the_same_plugin() {
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../templates/plugin/build.sh");
    let folder = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("installed");
    // Only the comparison runs, never the script.
    let check = |id: Option<&str>| {
        let bundle = folder.join(id.unwrap_or("none")).join("My Gain.vst3");
        std::fs::create_dir_all(bundle.join("Contents")).unwrap();
        if let Some(id) = id {
            let plist = format!("<plist version=\"1.0\"><dict><key>CFBundleIdentifier</key><string>{id}</string></dict></plist>");
            std::fs::write(bundle.join("Contents/Info.plist"), plist).unwrap();
        }
        let run = r#"set -euo pipefail; ID=com.example.my-gain; eval "$(sed -n '/^check_same_plugin()/,/^}/p' "$1")"; check_same_plugin "$2""#;
        let done = Command::new("/bin/bash").args(["-c", run, "bash"]).args([&script, &bundle]).output().unwrap();
        (done.status.code(), String::from_utf8(done.stderr).unwrap())
    };
    assert_eq!(check(Some("com.example.my-gain")), (Some(0), String::new()));
    let (code, why) = check(Some("com.example.other"));
    assert!(code == Some(1) && why.contains("is another plugin (com.example.other)"), "{code:?} {why}");
    let (code, why) = check(None);
    assert!(code == Some(1) && why.contains("is another plugin (without an id)"), "{code:?} {why}");
}

/// The demo plugin of the contract, as the library that a DAW loads.
#[test]
fn the_demo_plugin_loads_and_shows_its_parameters() {
    let example = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/demo");
    let plugin = Library::load(&build(&example, &target(), "demo")).create();
    let depth = plugin.param("depth");
    for title in ["engage", "swing", "rate", "slot", "roll", "fill"] {
        plugin.param(title);
    }
    plugin.start(48_000.0, 64);
    let (sound, _) = plugin.block([&[0.5; 64]; 2], Input { points: vec![(depth, 0, 0.75)], ..Input::default() });
    assert_eq!(sound[0], [0.5; 64]);
    assert_eq!(plugin.value(depth), 0.75);
}
