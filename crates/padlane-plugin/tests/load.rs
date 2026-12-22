//! Builds the example, loads the library and drives it as a DAW does.
mod host;
use host::{build, target, Input, Library};
use std::path::Path;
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
