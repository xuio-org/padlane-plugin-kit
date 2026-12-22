//! Opens the window of the demo plugin as a DAW does, without showing it. A program of its own: windows need the
//! main thread.
use padlane_plugin_test::{run_main_queue, stay_alone, Block, Host, Setup};
use std::path::Path;
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering::*};
use std::time::Duration;

fn wait() {
    run_main_queue(Duration::from_millis(200));
}

fn main() {
    stay_alone();
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    // A debug build: it ends the program if the audio thread asks for memory.
    let done = Command::new(env!("CARGO")).args(["build", "--offline", "-q", "-p", "demo", "--manifest-path"]).arg(root.join("Cargo.toml")).status();
    assert!(done.unwrap().success());
    let host = Host::load(root.join("target/debug/libdemo.dylib")).unwrap();

    let mut playing = host.instance().unwrap();
    let mut a = playing.window().unwrap().expect("a window");
    let other = host.instance().unwrap();
    let mut b = other.window().unwrap().expect("a window");
    playing.activate(&Setup::default()).unwrap();
    let stop = AtomicBool::new(false);

    std::thread::scope(|s| {
        let sound = s.spawn(|| {
            let mut blocks = 0;
            while !stop.load(Relaxed) {
                playing.process(&Block::default()).unwrap();
                blocks += 1;
                std::thread::sleep(Duration::from_millis(1));
            }
            blocks
        });
        a.open().unwrap();
        b.open().unwrap();
        wait();
        assert_eq!((a.views(), b.views()), (1, 1));

        let before = a.size();
        assert_eq!(a.resize(before.0 + 50, before.1 + 20), (before.0 + 50, before.1 + 20));
        assert_eq!(a.resize(1, 1), before, "smaller than the plugin allows");
        a.resize(before.0 + 50, before.1 + 20);
        wait();
        let picture = a.picture().unwrap();
        let scale = picture.width / (before.0 as usize + 50);
        assert_eq!((picture.width, picture.height), ((before.0 as usize + 50) * scale, (before.1 as usize + 20) * scale));
        assert!(picture.pixels.chunks(4).any(|p| p != &picture.pixels[..4]), "the window is empty");

        for _ in 0..3 {
            a.close();
            assert_eq!((a.views(), b.views()), (0, 1), "only this one closes");
            a.open().unwrap();
            wait();
            assert_eq!(a.views(), 1);
        }
        stop.store(true, Relaxed);
        assert!(sound.join().unwrap() > 100, "the sound went on");
    });

    // The host may let go in any order, also of an open window.
    drop(playing);
    wait();
    drop(a);
    drop(b);
    drop(other);
    wait();
    println!("window: ok");
}
