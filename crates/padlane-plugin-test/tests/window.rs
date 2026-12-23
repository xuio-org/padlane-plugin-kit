//! Opens the window of the demo plugin as a DAW does, without showing it. A program of its own: windows need the
//! main thread.
use padlane_plugin_test::window::Mouse::{Down, Drag, Up};
use padlane_plugin_test::{run_main_queue, stay_alone, Block, Edit, Host, Instance, Setup};
use std::path::Path;
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering::*};
use std::time::Duration;

fn wait() {
    run_main_queue(Duration::from_millis(200));
}

/// Stops the sound also when a test fails: otherwise the program would wait for it forever.
struct Stop<'a>(&'a AtomicBool);

impl Drop for Stop<'_> {
    fn drop(&mut self) {
        self.0.store(true, Relaxed);
    }
}

/// What Live hears when somebody uses the panel of the demo plugin.
fn controls(demo: &Instance) {
    let id = |name| demo.param(name).unwrap().id;
    let (depth, rate, slot, fill) = (id("Depth"), id("Rate"), id("Slot"), id("Fill"));
    let mut heard = 0;
    let mut news = || {
        wait();
        let all = demo.edits();
        let new: Vec<Edit> = all[heard..].iter().filter(|e| !matches!(e, Edit::Unsaved)).copied().collect();
        heard = all.len();
        new
    };
    let mut window = demo.window().unwrap().unwrap();
    window.open().unwrap();
    news();

    // The slider of Depth goes from x = 8 to 108.
    window.mouse(Down, 58.0, 92.0);
    window.mouse(Drag, 80.0, 92.0);
    let new = news();
    assert!(matches!(new[..], [Edit::Begin(a), .., Edit::Perform(b, v)] if a == depth && b == depth && v > 0.6), "{new:?}");
    window.mouse(Up, 80.0, 92.0);
    assert_eq!(news(), [Edit::End(depth)]);

    // The painted boxes: the third one, in one click.
    window.mouse(Down, 66.0, 135.0);
    window.mouse(Up, 66.0, 135.0);
    let new = news();
    assert!(matches!(new[..], [Edit::Begin(a), Edit::Perform(b, v), Edit::End(c)] if [a, b, c] == [slot; 3] && (v - 2.0 / 7.0).abs() < 1e-6), "{new:?}");

    // The list of Rate opens with one click, the next one picks.
    window.mouse(Down, 58.0, 113.0);
    window.mouse(Up, 58.0, 113.0);
    assert_eq!(news(), []);
    window.mouse(Down, 32.0, 199.0);
    window.mouse(Up, 32.0, 199.0);
    assert_eq!(news(), [Edit::Begin(rate), Edit::Perform(rate, 1.0), Edit::End(rate)], "the last of four");

    // Closed in the middle of a drag, and of a hold.
    window.mouse(Down, 58.0, 92.0);
    window.mouse(Drag, 30.0, 92.0);
    assert!(!news().contains(&Edit::End(depth)));
    window.close();
    assert_eq!(news(), [Edit::End(depth)], "a drag ends when the window closes");
    window.open().unwrap();
    wait();
    window.mouse(Down, 57.0, 157.0);
    assert_eq!(demo.value(fill), 1.0);
    window.close();
    assert_eq!(demo.value(fill), 0.0, "a hold ends when the window closes");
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
        let sounding = Stop(&stop);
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
        drop(sounding);
        assert!(sound.join().unwrap() > 100, "the sound went on");
    });

    controls(&host.instance().unwrap());

    // The host may let go in any order, also of an open window.
    drop(playing);
    wait();
    drop(a);
    drop(b);
    drop(other);
    wait();
    println!("window: ok");
}
