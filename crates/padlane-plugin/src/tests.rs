//! The shell through its VST3 functions, with a small effect: gain, a recording, and a panic on demand.
use crate::core::{lock, param_id};
use crate::model::*;
use crate::vst::Shell;
use crate::{Audio, Context, Control, Number, Plugin, Setup, Trigger};
use std::time::{Duration, Instant};
use vst3::Steinberg::Vst::*;
use vst3::Steinberg::*;

struct Gain {
    gain: Number,
    boom: Trigger,
    /// The first sample it ever heard.
    recorded: Option<f32>,
}
struct Behind(Number);

impl Plugin for Gain {
    type Control = Behind;
    fn manifest() -> Manifest {
        let gain = Type::number(0.0, 1.0).unit("%").value().default(0.5).automate();
        let args = Command::new(CommandClass::Edit).arg("to", Type::number(0.0, 1.0).required());
        Manifest::new("org.example.gain", "Gain", "0.1.0", Class::Effect)
            .value("gain", gain)
            .value("first", Type::number(0.0, 1.0).value().read_only())
            .trigger("boom", Press::new().automate())
            .command("turn", args)
            .command("fail", Command::new(CommandClass::Read))
    }
    fn new(setup: &Setup) -> (Self, Behind) {
        let gain = setup.number("gain");
        (Gain { gain: gain.clone(), boom: setup.trigger("boom"), recorded: None }, Behind(gain))
    }
    fn process(&mut self, audio: &mut Audio, ctx: &mut Context) {
        if ctx.presses(&self.boom).next().is_some() {
            panic!("boom");
        }
        let first = *self.recorded.get_or_insert(audio.left[0]);
        audio.left.iter_mut().enumerate().for_each(|(i, s)| *s *= ctx.at(&self.gain, i) as f32);
        audio.right.fill(first);
    }
}
impl Control for Behind {
    fn command(&mut self, name: &str, args: &Value) -> Result<Value, PluginError> {
        assert_ne!(name, "fail", "as asked");
        self.0.set(args["to"].as_f64().unwrap());
        Ok(Value::Null)
    }
}

fn start(shell: &Shell<Gain>, rate: f64, max: i32, offline: bool) {
    let mode = if offline { ProcessModes_::kOffline } else { ProcessModes_::kRealtime };
    let mut setup = ProcessSetup { processMode: mode as i32, symbolicSampleSize: 0, maxSamplesPerBlock: max, sampleRate: rate };
    unsafe {
        assert_eq!(shell.setupProcessing(&mut setup), kResultOk);
        assert_eq!(shell.setActive(1), kResultOk);
    }
}

/// One block in place, both channels `v`. Answers left and right.
fn block(shell: &Shell<Gain>, v: f32, frames: usize) -> [Vec<f32>; 2] {
    let mut sound = [vec![v; frames], vec![v; frames]];
    let mut list = [sound[0].as_mut_ptr(), sound[1].as_mut_ptr()];
    unsafe {
        let mut bus: AudioBusBuffers = std::mem::zeroed();
        bus.numChannels = 2;
        bus.__field0.channelBuffers32 = list.as_mut_ptr();
        let mut d: ProcessData = std::mem::zeroed();
        (d.numSamples, d.numInputs, d.numOutputs) = (frames as i32, 1, 1);
        let bus: *mut AudioBusBuffers = &mut bus;
        (d.inputs, d.outputs) = (bus, bus);
        assert_eq!(shell.process(&mut d), kResultOk);
    }
    sound
}

fn call(shell: &Shell<Gain>, name: &str, args: Value) -> Result<Value, PluginError> {
    let (tx, rx) = std::sync::mpsc::channel();
    shell.instance.call(name, args, Box::new(move |r| tx.send(r).unwrap()));
    rx.recv_timeout(Duration::from_secs(5)).unwrap()
}

#[test]
fn plays_and_keeps_its_recording() {
    let shell = Shell::<Gain>::new().unwrap();
    assert_eq!(block(&shell, 0.8, 8)[0], [0.8; 8], "unchanged before the start");
    start(&shell, 48000.0, 64, false);
    assert_eq!(block(&shell, 0.8, 64), [vec![0.4; 64], vec![0.8; 64]]);
    unsafe { shell.setActive(0) };
    // Same rate, larger blocks, offline: the recording is still there.
    start(&shell, 48000.0, 512, true);
    assert_eq!(block(&shell, 0.2, 300), [vec![0.1; 300], vec![0.8; 300]]);
    start(&shell, 96000.0, 512, false);
    assert_eq!(block(&shell, 0.2, 300)[1], [0.2; 300], "built new for the new rate");
}

#[test]
fn a_panic_costs_a_moment_and_no_values() {
    let shell = Shell::<Gain>::new().unwrap();
    start(&shell, 48000.0, 64, false);
    let core = shell.instance.core.clone();
    core.store.set(core.store.id("gain").unwrap(), 0.25);
    core.store.trigger(core.store.id("boom").unwrap());
    assert_eq!(block(&shell, 0.8, 64), [vec![0.8; 64], vec![0.8; 64]], "dry");
    let since = Instant::now();
    while block(&shell, 0.8, 64)[0][0] != 0.2 {
        assert!(since.elapsed() < Duration::from_millis(100));
        std::thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(core.take_log().iter().filter(|l| l.msg.contains("boom")).count(), 1);
}

#[test]
fn commands_run_beside_the_sound() {
    let shell = Shell::<Gain>::new().unwrap();
    assert_eq!(call(&shell, "turn", Value::Null).unwrap_err().code, Code::Busy);
    start(&shell, 48000.0, 64, false);
    assert_eq!(call(&shell, "fail", Value::Null).unwrap_err().code, Code::Panic);
    assert_eq!(call(&shell, "turn", Value::object([("to", 1.0)])), Ok(Value::Null));
    assert_eq!(block(&shell, 0.8, 64)[0], [0.8; 64]);
}

#[test]
fn parameters_move_exactly_and_the_state_comes_back() {
    let shell = Shell::<Gain>::new().unwrap();
    start(&shell, 48000.0, 64, false);
    let core = &shell.instance.core;
    let (gain, boom) = (core.store.id("gain").unwrap(), core.store.id("boom").unwrap());
    let mut side = lock(&shell.instance.side);
    let b = &mut side.as_mut().unwrap().block;
    b.begin(core);
    b.param(core, param_id("gain"), [(9, 1.0)].into_iter());
    b.param(core, param_id("boom"), [(3, 1.0), (4, 0.0), (4, 1.0)].into_iter());
    assert_eq!([4, 9, 20].map(|i| b.at(core, gain, core.param_of(gain), i)), [0.75, 1.0, 1.0]);
    assert_eq!(b.presses.iter().map(|p| (p.id, p.sample)).collect::<Vec<_>>(), [(boom, 3), (boom, 4)]);
    b.done();
    // What Live sends back is no new movement.
    core.telling_live(0, 0.3);
    b.begin(core);
    b.param(core, param_id("gain"), [(0, 0.3)].into_iter());
    assert_eq!(core.store.get(gain), 1.0);
    drop(side);

    let saved = core.save();
    let copy = Shell::<Gain>::new().unwrap();
    copy.instance.core.load(&saved).unwrap();
    assert_eq!(copy.instance.core.store.get(gain), 1.0);
    assert_ne!(copy.instance.core.instance(), core.instance(), "a duplicate gets its own id");
    unsafe { assert_eq!(copy.getParamNormalized(param_id("gain")), 1.0) };
}
