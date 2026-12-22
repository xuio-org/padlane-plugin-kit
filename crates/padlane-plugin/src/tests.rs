//! The shell through its VST3 functions, with a small effect: gain, a recording, and a panic on demand.
use crate::core::{lock, param_id};
use crate::model::*;
use crate::vst::Shell;
use crate::{model, Audio, Context, Control, Hold, Number, Plugin, Setup, Trigger};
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

fn start<P: Plugin>(shell: &Shell<P>, rate: f64, max: i32, offline: bool) {
    let mode = if offline { ProcessModes_::kOffline } else { ProcessModes_::kRealtime };
    let mut setup = ProcessSetup { processMode: mode as i32, symbolicSampleSize: 0, maxSamplesPerBlock: max, sampleRate: rate };
    unsafe {
        assert_eq!(shell.setupProcessing(&mut setup), kResultOk);
        assert_eq!(shell.setActive(1), kResultOk);
    }
}

/// One block in place, both channels `v`. Answers left and right.
fn block<P: Plugin>(shell: &Shell<P>, v: f32, frames: usize) -> [Vec<f32>; 2] {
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

/// Answers how often its hold was pressed and let go, instead of sound.
struct Held(Hold, crate::Event);
impl Plugin for Held {
    type Control = ();
    fn manifest() -> Manifest {
        let on = Type::Bool.required();
        Manifest::new("org.example.held", "Held", "0.1.0", Class::Effect)
            .hold("grip", Press::new())
            .event("edge", model::Event::new().field("on", on))
    }
    fn new(setup: &Setup) -> (Self, ()) {
        (Held(setup.hold("grip"), setup.event("edge")), ())
    }
    fn process(&mut self, audio: &mut Audio, ctx: &mut Context) {
        audio.left.fill(0.0);
        audio.right.fill(0.0);
        for e in ctx.edges(&self.0) {
            if e.on { audio.left[0] += 1.0 } else { audio.right[0] += 1.0 }
            ctx.emit(&self.1, &[e.on as u8 as f64]);
        }
    }
}

#[test]
fn a_hold_from_outside_and_its_events() {
    let shell = Shell::<Held>::new().unwrap();
    start(&shell, 48000.0, 64, false);
    let core = shell.instance.core.clone();
    let grip = core.store.id("grip").unwrap();
    let edges = || block(&shell, 1.0, 64).map(|side| side[0]);
    let hold = |by: &str, on| core.store.hold(grip, by, on).map(drop).unwrap();

    hold("a", true);
    assert_eq!([edges(), edges()], [[1.0, 0.0], [0.0, 0.0]]);
    hold("b", true);
    hold("a", false);
    assert_eq!(edges(), [0.0, 0.0], "b still holds it");
    core.store.release_all_remote();
    assert_eq!(edges(), [0.0, 1.0]);
    // A tap that is over before the next block.
    hold("a", true);
    hold("a", false);
    assert_eq!([edges(), edges()], [[1.0, 1.0], [0.0, 0.0]]);

    let (mut events, since) = (Vec::new(), Instant::now());
    while events.len() < 4 && since.elapsed() < Duration::from_secs(5) {
        events.extend(core.take_events());
        std::thread::sleep(Duration::from_millis(1));
    }
    let on: Vec<_> = events.iter().map(|e| (e.name.as_str(), e.data["on"].as_bool().unwrap())).collect();
    assert_eq!(on, [("edge", true), ("edge", false), ("edge", true), ("edge", false)]);
}

/// The attributes of a track as Live sends them.
struct TrackInfo;
impl vst3::Class for TrackInfo {
    type Interfaces = (IAttributeList,);
}
#[allow(non_snake_case)]
impl IAttributeListTrait for TrackInfo {
    unsafe fn setInt(&self, _id: IAttrID, _v: int64) -> tresult {
        kNotImplemented
    }
    unsafe fn getInt(&self, id: IAttrID, v: *mut int64) -> tresult {
        if std::ffi::CStr::from_ptr(id) != std::ffi::CStr::from_ptr(ChannelContext::kChannelIndexKey) {
            return kResultFalse;
        }
        *v = 3;
        kResultOk
    }
    unsafe fn setFloat(&self, _id: IAttrID, _v: f64) -> tresult {
        kNotImplemented
    }
    unsafe fn getFloat(&self, _id: IAttrID, _v: *mut f64) -> tresult {
        kResultFalse
    }
    unsafe fn setString(&self, _id: IAttrID, _s: *const TChar) -> tresult {
        kNotImplemented
    }
    unsafe fn getString(&self, id: IAttrID, to: *mut TChar, bytes: uint32) -> tresult {
        if std::ffi::CStr::from_ptr(id) != std::ffi::CStr::from_ptr(ChannelContext::kChannelNameKey) {
            return kResultFalse;
        }
        let name: Vec<u16> = "Bass ü\0".encode_utf16().collect();
        assert!(bytes as usize >= name.len() * 2);
        std::ptr::copy_nonoverlapping(name.as_ptr(), to, name.len());
        kResultOk
    }
    unsafe fn setBinary(&self, _id: IAttrID, _data: *const std::ffi::c_void, _size: uint32) -> tresult {
        kNotImplemented
    }
    unsafe fn getBinary(&self, _id: IAttrID, _data: *mut *const std::ffi::c_void, _size: *mut uint32) -> tresult {
        kResultFalse
    }
}

#[test]
fn the_track_name_arrives() {
    use vst3::Steinberg::Vst::ChannelContext::IInfoListenerTrait;
    let shell = Shell::<Held>::new().unwrap();
    let info = vst3::ComWrapper::new(TrackInfo);
    unsafe {
        assert_eq!(shell.setChannelContextInfos(info.as_com_ref().unwrap().as_ptr()), kResultOk);
        assert_eq!(shell.setChannelContextInfos(std::ptr::null_mut()), kInvalidArgument);
    }
    let track = shell.instance.core.track();
    assert_eq!((track.name.as_deref(), track.index, track.colour), (Some("Bass ü"), Some(3), None));
}
