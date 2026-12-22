//! The shell through its VST3 functions, with a small effect: gain, a recording, and a panic on demand.
use crate::core::lock;
use crate::model::*;
use crate::vst::Shell;
use crate::{model, Audio, Context, Control, Hold, Number, Plugin, Setup, Trigger};
use std::time::{Duration, Instant};
use vst3::Steinberg::Vst::*;
use vst3::Steinberg::*;

#[cfg(feature = "window")]
mod window;
mod beat;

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
    block_at(shell, v, frames, None)
}

/// The same with what the host reports about its transport.
fn block_at<P: Plugin>(shell: &Shell<P>, v: f32, frames: usize, mut context: Option<ProcessContext>) -> [Vec<f32>; 2] {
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
        d.processContext = context.as_mut().map_or(std::ptr::null_mut(), |c| c);
        assert_eq!(shell.process(&mut d), kResultOk);
    }
    sound
}

fn call<P: Plugin>(shell: &Shell<P>, name: &str, args: Value) -> Result<Value, PluginError> {
    shell.instance.call(name, &args)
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
    assert_eq!(call(&shell, "turn", Value::object([("to", 1.0)])).unwrap_err().code, Code::Busy);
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
    b.begin(core, 64);
    b.param(core, param_id("gain"), [(9, 1.0)].into_iter());
    b.param(core, param_id("boom"), [(3, 1.0), (4, 0.0), (4, 1.0)].into_iter());
    assert_eq!([4, 9, 20].map(|i| b.at(core, gain, core.param_of(gain), i)), [0.75, 1.0, 1.0]);
    assert_eq!(b.presses.iter().map(|p| (p.id, p.sample)).collect::<Vec<_>>(), [(boom, 3), (boom, 4)]);
    b.done();
    // What Live sends back is no new movement.
    core.telling_live(0, 0.3);
    b.begin(core, 64);
    b.param(core, param_id("gain"), [(0, 0.3)].into_iter());
    assert_eq!(core.store.get(gain), 1.0);
    drop(side);

    let saved = core.save();
    let copy = Shell::<Gain>::new().unwrap();
    copy.instance.core.load(&saved).unwrap();
    assert_eq!(copy.instance.core.store.get(gain), 1.0);
    unsafe { assert_eq!(copy.getParamNormalized(param_id("gain")), 1.0) };
}

/// Live duplicates a device: the copy has the saved state of the first one, and with it its id.
#[cfg(feature = "padlane")]
#[test]
fn a_duplicate_says_so_and_ids_stay() {
    use padlane_link::{transcript::FakeHost, Link};
    let mut host = FakeHost::new().unwrap();
    let link = Link::new(host.path());
    let make = || {
        let mut shell = Shell::<Gain>::new().unwrap();
        std::sync::Arc::get_mut(&mut shell.instance.padlane).unwrap().link = Some(link.clone());
        shell
    };
    let mut hello = || {
        let hello = host.next(Duration::from_secs(5)).unwrap();
        assert_eq!(hello["ev"], "hello", "{hello}");
        (hello["instance"].as_str().unwrap().to_string(), hello["duplicate"].as_bool().unwrap())
    };
    let id = |saved: &str| serde_json::from_str::<serde_json::Value>(saved).unwrap()["instance"].as_str().unwrap().to_string();

    let first = make();
    start(&first, 48000.0, 64, false);
    let saved = first.instance.core.save();
    assert_eq!(hello(), (id(&saved), false));
    let copy = make();
    copy.instance.load(&saved).unwrap();
    start(&copy, 48000.0, 64, false);
    let own = id(&copy.instance.core.save());
    assert_ne!(own, id(&saved));
    assert_eq!(hello(), (own.clone(), true));
    // A preset, or an undo in Live, also while it is switched off.
    copy.instance.load(&saved).unwrap();
    assert_eq!(id(&copy.instance.core.save()), own);
    unsafe { copy.setActive(0) };
    copy.instance.load(&saved).unwrap();
    assert_eq!(id(&copy.instance.core.save()), own);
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
struct TrackInfo {
    name: String,
    index: i64,
    colour: Option<i64>,
}
impl vst3::Class for TrackInfo {
    type Interfaces = (IAttributeList,);
}
#[allow(non_snake_case)]
impl IAttributeListTrait for TrackInfo {
    unsafe fn setInt(&self, _id: IAttrID, _v: int64) -> tresult {
        kNotImplemented
    }
    unsafe fn getInt(&self, id: IAttrID, v: *mut int64) -> tresult {
        let is = |key| std::ffi::CStr::from_ptr(id) == std::ffi::CStr::from_ptr(key);
        *v = match self.colour {
            _ if is(ChannelContext::kChannelIndexKey) => self.index,
            Some(colour) if is(ChannelContext::kChannelColorKey) => colour,
            _ => return kResultFalse,
        };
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
        let name: Vec<u16> = self.name.encode_utf16().chain([0]).collect();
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
fn a_call_without_samples_leaves_presses_where_they_can_be_forgotten() {
    let shell = Shell::<Held>::new().unwrap();
    start(&shell, 48000.0, 64, false);
    let store = &shell.instance.core.store;
    let grip = store.id("grip").unwrap();
    let tap = || [true, false].iter().for_each(|on| assert!(store.hold(grip, "a", *on).is_ok()));
    tap();
    block(&shell, 1.0, 0);
    assert_eq!(block(&shell, 1.0, 64).map(|side| side[0]), [1.0, 1.0], "it comes with the next sound");
    tap();
    block(&shell, 1.0, 0);
    store.forget_presses();
    assert_eq!(block(&shell, 1.0, 64).map(|side| side[0]), [0.0, 0.0]);
}

#[test]
fn loop_markers_count_only_while_looping_is_on() {
    use ProcessContext_::StatesAndFlags_::*;
    let mut c: ProcessContext = unsafe { std::mem::zeroed() };
    (c.cycleStartMusic, c.cycleEndMusic) = (4.0, 8.0);
    c.state = kCycleValid as u32;
    assert_eq!(crate::vst::host_time(&c).cycle, None);
    c.state |= kCycleActive as u32;
    assert_eq!(crate::vst::host_time(&c).cycle, Some((4.0, 8.0)));
}

#[test]
fn the_track_name_arrives() {
    use vst3::Steinberg::Vst::ChannelContext::IInfoListenerTrait;
    let shell = Shell::<Held>::new().unwrap();
    let info = vst3::ComWrapper::new(TrackInfo { name: "Bass ü".into(), index: 3, colour: None });
    unsafe {
        assert_eq!(shell.setChannelContextInfos(info.as_com_ref().unwrap().as_ptr()), kResultOk);
        assert_eq!(shell.setChannelContextInfos(std::ptr::null_mut()), kInvalidArgument);
    }
    let track = shell.instance.core.track();
    assert_eq!((track.name.as_deref(), track.index, track.colour), (Some("Bass ü"), Some(3), None));
}

/// The demo plugin's own file: only in here can its commands be called without a connection.
#[path = "../../../examples/demo/src/demo.rs"]
mod demo;

/// What section 10 of the contract says.
#[test]
fn the_demo_plugin_does_what_the_contract_says() {
    let shell = Shell::<demo::Demo>::new().unwrap();
    start(&shell, 48000.0, 64, false);
    let core = shell.instance.core.clone();
    let value = |name: &str| core.store.value(core.store.id(name).unwrap());
    let ask = |name: &str, args: &str| call(&shell, name, Value::from_json(&serde_json::from_str(args).unwrap()));
    let int = |name: &str, n: i64| Ok(Value::object([(name, n)]));

    let mut pattern = vec![Value::Int(-1); 16];
    assert_eq!(value("pattern"), Value::List(pattern.clone()));
    assert_eq!(ask("paint", r#"{"steps": [0, 4, 8], "slice": 3}"#), int("changed", 3));
    [0, 4, 8].into_iter().for_each(|i| pattern[i] = Value::Int(3));
    assert_eq!(value("pattern"), Value::List(pattern));
    assert_eq!(ask("paint", r#"{"steps": [], "slice": 3}"#).unwrap_err().code, Code::Own("empty".into()));
    assert_eq!(ask("boom", "{}").unwrap_err().code, Code::Panic);
    ask("freeze", r#"{"on": true}"#).unwrap();
    assert_eq!(value("frozen"), Value::Bool(true));
    ask("capture", "{}").unwrap();
    assert_eq!(value("loop").to_json(), serde_json::json!({"beats": 4, "columns": 8, "data": "gX+Bf4F/gX+Bf4F/gX+Bfw=="}));

    let roll = core.store.id("roll").unwrap();
    core.store.trigger(roll);
    core.store.trigger(roll);
    assert_eq!(block(&shell, -0.5, 64), [vec![-0.5; 64], vec![-0.5; 64]], "the sound passes through");
    assert_eq!(ask("peek", "{}"), int("rolls", 2));
    let (mut events, since) = (Vec::new(), Instant::now());
    while events.len() < 2 && since.elapsed() < Duration::from_secs(5) {
        events.extend(core.take_events());
        std::thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(events.iter().map(|e| e.data["index"].as_i64().unwrap()).collect::<Vec<_>>(), [1, 2]);

    let stream = |name: &str| core.store.manifest().streams.iter().position(|(n, _)| n == name).unwrap();
    assert_eq!(core.streams[stream("level")].read_level(), Some(0.5));
    // The playhead: standing, in the first beat, and in the last beat of the second pass.
    let playhead = |beats: f64, playing: bool| {
        let mut side = lock(&shell.instance.side);
        let side = side.as_mut().unwrap();
        let host = crate::transport::HostTime { playing, tempo: 120.0, beats, ..Default::default() };
        side.begin(&core, 1_000_000_000, 64);
        side.run(&core, &host, 64, |_, sound| sound.into_iter().for_each(|s| s.fill(0.0)), |_, _| {});
        core.streams[stream("playhead")].read_anchor().unwrap()
    };
    let m = playhead(0.0, false);
    assert_eq!((m.running, m.pos, m.length, m.next), (false, 0.0, 4.0, None));
    let m = playhead(0.5, true);
    assert_eq!((m.running, m.pos, m.per_sec, m.next), (true, 0.5, 2.0, None));
    let m = playhead(7.5, true);
    let next = m.next.unwrap();
    assert_eq!((m.pos, m.fields[1], next.pos, next.fields[1]), (3.5, 1.0, 0.0, 2.0));
    assert_eq!(next.at_ns - m.at_ns, 250_000_000);
}

#[cfg(feature = "padlane")]
mod transcripts;
