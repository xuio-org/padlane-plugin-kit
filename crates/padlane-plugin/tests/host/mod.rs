//! A very small VST3 host for the tests: loads a built library and calls it the way a DAW does.
#![allow(non_snake_case, dead_code)]
use std::cell::{Cell, RefCell};
use std::ffi::c_void;
use std::path::{Path, PathBuf};
use std::process::Command;
use vst3::Steinberg::Vst::*;
use vst3::Steinberg::*;
use vst3::{Class, ComPtr, ComWrapper, Interface};

/// Builds the package in `folder` and answers its library.
pub fn build(folder: &Path, target: &Path, name: &str) -> PathBuf {
    let done = Command::new(env!("CARGO"))
        .args(["build", "--offline", "--manifest-path"])
        .arg(folder.join("Cargo.toml"))
        .arg("--target-dir")
        .arg(target)
        .output()
        .expect("cargo runs");
    assert!(done.status.success(), "{}", String::from_utf8_lossy(&done.stderr));
    target.join("debug").join(format!("lib{name}.dylib"))
}

/// Where this workspace builds.
pub fn target() -> PathBuf {
    Path::new(env!("CARGO_TARGET_TMPDIR")).parent().expect("target/tmp has a parent").into()
}

/// An `IBStream` in memory. `step` is the most bytes one call moves, since hosts may answer in parts.
pub struct Stream {
    pub bytes: RefCell<Vec<u8>>,
    at: Cell<usize>,
    step: usize,
}
impl Stream {
    pub fn new(bytes: Vec<u8>, step: usize) -> ComWrapper<Stream> {
        ComWrapper::new(Stream { bytes: RefCell::new(bytes), at: Cell::new(0), step })
    }
}
impl Class for Stream {
    type Interfaces = (IBStream,);
}
impl IBStreamTrait for Stream {
    unsafe fn read(&self, to: *mut c_void, len: int32, done: *mut int32) -> tresult {
        let bytes = self.bytes.borrow();
        let n = (len as usize).min(self.step).min(bytes.len() - self.at.get());
        std::ptr::copy_nonoverlapping(bytes[self.at.get()..].as_ptr(), to.cast(), n);
        self.at.set(self.at.get() + n);
        if let Some(done) = done.as_mut() {
            *done = n as i32;
        }
        kResultOk
    }
    unsafe fn write(&self, from: *mut c_void, len: int32, done: *mut int32) -> tresult {
        let n = (len as usize).min(self.step);
        self.bytes.borrow_mut().extend_from_slice(std::slice::from_raw_parts(from.cast(), n));
        if let Some(done) = done.as_mut() {
            *done = n as i32;
        }
        kResultOk
    }
    unsafe fn seek(&self, _pos: int64, _mode: int32, _at: *mut int64) -> tresult {
        kNotImplemented
    }
    unsafe fn tell(&self, _pos: *mut int64) -> tresult {
        kNotImplemented
    }
}

/// One parameter's points in a block.
pub struct Queue {
    id: ParamID,
    points: RefCell<Vec<(i32, f64)>>,
}
impl Class for Queue {
    type Interfaces = (IParamValueQueue,);
}
impl IParamValueQueueTrait for Queue {
    unsafe fn getParameterId(&self) -> ParamID {
        self.id
    }
    unsafe fn getPointCount(&self) -> int32 {
        self.points.borrow().len() as i32
    }
    unsafe fn getPoint(&self, index: int32, offset: *mut int32, value: *mut ParamValue) -> tresult {
        let Some(&(o, v)) = self.points.borrow().get(index as usize) else { return kInvalidArgument };
        (*offset, *value) = (o, v);
        kResultOk
    }
    unsafe fn addPoint(&self, offset: int32, value: ParamValue, index: *mut int32) -> tresult {
        let mut points = self.points.borrow_mut();
        *index = points.len() as i32;
        points.push((offset, value));
        kResultOk
    }
}

/// Parameter id and its points: sample, value from 0 to 1.
pub type Moves = Vec<(ParamID, Vec<(i32, f64)>)>;

#[derive(Default)]
pub struct Changes(RefCell<Vec<ComWrapper<Queue>>>);
impl Changes {
    pub fn all(&self) -> Moves {
        self.0.borrow().iter().map(|q| (q.id, q.points.borrow().clone())).collect()
    }
}
impl Class for Changes {
    type Interfaces = (IParameterChanges,);
}
impl IParameterChangesTrait for Changes {
    unsafe fn getParameterCount(&self) -> int32 {
        self.0.borrow().len() as i32
    }
    unsafe fn getParameterData(&self, index: int32) -> *mut IParamValueQueue {
        self.0.borrow().get(index as usize).map_or(std::ptr::null_mut(), |q| q.as_com_ref().unwrap().as_ptr())
    }
    unsafe fn addParameterData(&self, id: *const ParamID, index: *mut int32) -> *mut IParamValueQueue {
        let mut all = self.0.borrow_mut();
        let at = all.iter().position(|q| q.id == *id).unwrap_or_else(|| {
            all.push(ComWrapper::new(Queue { id: *id, points: RefCell::default() }));
            all.len() - 1
        });
        *index = at as i32;
        all[at].as_com_ref().unwrap().as_ptr()
    }
}

pub struct Events(pub Vec<Event>);
impl Class for Events {
    type Interfaces = (IEventList,);
}
impl IEventListTrait for Events {
    unsafe fn getEventCount(&self) -> int32 {
        self.0.len() as i32
    }
    unsafe fn getEvent(&self, index: int32, e: *mut Event) -> tresult {
        let Some(from) = self.0.get(index as usize) else { return kInvalidArgument };
        *e = *from;
        kResultOk
    }
    unsafe fn addEvent(&self, _e: *mut Event) -> tresult {
        kNotImplemented
    }
}

/// What goes into one block besides the sound.
#[derive(Default)]
pub struct Input {
    /// Parameter id, sample, value from 0 to 1.
    pub points: Vec<(ParamID, i32, f64)>,
    pub events: Vec<Event>,
    pub context: Option<ProcessContext>,
}

/// Tests never talk to a Padlane Host that happens to run on this Mac.
fn stay_alone() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        if std::env::var_os("PADLANE_PLUGINS_SOCK").is_none() {
            std::env::set_var("PADLANE_PLUGINS_SOCK", "/var/empty/nobody.sock");
        }
    });
}

/// A loaded library.
pub struct Library {
    factory: ComPtr<IPluginFactory>,
    /// Not there for a plugin that is part of the test itself.
    lib: Option<libloading::Library>,
}

impl Library {
    /// A plugin that is part of the test.
    pub fn inside<P: padlane_plugin::Plugin>() -> Library {
        stay_alone();
        // SAFETY: the function answers an owned factory.
        let factory = unsafe { ComPtr::from_raw(padlane_plugin::vst::factory::<P>().cast()) };
        Library { factory: factory.expect("a factory"), lib: None }
    }

    pub fn load(path: &Path) -> Library {
        stay_alone();
        // SAFETY: we built the library; its entry points have the VST3 signatures.
        unsafe {
            let lib = libloading::Library::new(path).expect("the library loads");
            let entry = lib.get::<unsafe extern "system" fn(*mut c_void) -> bool>(b"bundleEntry").expect("bundleEntry");
            assert!(entry(std::ptr::null_mut()));
            let get = lib.get::<unsafe extern "system" fn() -> *mut IPluginFactory>(b"GetPluginFactory").expect("GetPluginFactory");
            let factory = ComPtr::from_raw(get()).expect("a factory");
            Library { factory, lib: Some(lib) }
        }
    }

    pub fn classes(&self) -> Vec<PClassInfo> {
        // SAFETY: plain data, filled by the factory.
        unsafe {
            (0..self.factory.countClasses())
                .map(|i| {
                    let mut info: PClassInfo = std::mem::zeroed();
                    assert_eq!(self.factory.getClassInfo(i, &mut info), kResultOk);
                    info
                })
                .collect()
        }
    }

    /// A new instance of the first class, initialized as a host does it.
    pub fn create(&self) -> Loaded {
        let class = self.classes()[0].cid;
        let mut obj = std::ptr::null_mut();
        // SAFETY: createInstance answers an owned IComponent, as asked.
        unsafe {
            let made = self.factory.createInstance(class.as_ptr(), IComponent::IID.as_ptr().cast(), &mut obj);
            assert_eq!(made, kResultOk);
            let component = ComPtr::from_raw(obj.cast::<IComponent>()).expect("an instance");
            assert_eq!(component.initialize(std::ptr::null_mut()), kResultOk);
            let audio = component.cast().expect("IAudioProcessor");
            let edit = component.cast().expect("IEditController");
            Loaded { component, audio, edit }
        }
    }
}

/// One instance in a loaded library.
pub struct Loaded {
    pub component: ComPtr<IComponent>,
    pub audio: ComPtr<IAudioProcessor>,
    pub edit: ComPtr<IEditController>,
}

impl Loaded {
    pub fn start(&self, rate: f64, max_block: i32) {
        let mut setup = ProcessSetup {
            processMode: ProcessModes_::kRealtime as i32,
            symbolicSampleSize: SymbolicSampleSizes_::kSample32 as i32,
            maxSamplesPerBlock: max_block,
            sampleRate: rate,
        };
        // SAFETY: the calls of a host, in its order.
        unsafe {
            assert_eq!(self.audio.setupProcessing(&mut setup), kResultOk);
            assert_eq!(self.component.setActive(1), kResultOk);
            assert_eq!(self.audio.setProcessing(1), kResultOk);
        }
    }

    pub fn stop(&self) {
        // SAFETY: as above.
        unsafe {
            assert_eq!(self.audio.setProcessing(0), kResultOk);
            assert_eq!(self.component.setActive(0), kResultOk);
        }
    }

    /// The parameters by title.
    pub fn param(&self, title: &str) -> ParamID {
        // SAFETY: plain data, filled by the plugin.
        unsafe {
            for i in 0..self.edit.getParameterCount() {
                let mut info: ParameterInfo = std::mem::zeroed();
                assert_eq!(self.edit.getParameterInfo(i, &mut info), kResultOk);
                let name: Vec<u16> = info.title.iter().take_while(|c| **c != 0).copied().collect();
                if String::from_utf16_lossy(&name).eq_ignore_ascii_case(title) {
                    return info.id;
                }
            }
        }
        panic!("no parameter {title}");
    }

    pub fn value(&self, id: ParamID) -> f64 {
        // SAFETY: a plain question.
        unsafe { self.edit.getParamNormalized(id) }
    }

    /// One block with separate input and output buffers. Answers the sound and the parameter changes.
    pub fn block(&self, sound: [&[f32]; 2], input: Input) -> ([Vec<f32>; 2], Moves) {
        let frames = sound[0].len();
        let mut from = sound.map(<[f32]>::to_vec);
        let mut to = [vec![f32::NAN; frames], vec![f32::NAN; frames]];
        let mut from_list = [from[0].as_mut_ptr(), from[1].as_mut_ptr()];
        let mut to_list = [to[0].as_mut_ptr(), to[1].as_mut_ptr()];
        let (changes, out) = (ComWrapper::new(Changes::default()), ComWrapper::new(Changes::default()));
        let events = ComWrapper::new(Events(input.events));
        let mut context = input.context;
        // SAFETY: every pointer lives until the end of this function.
        unsafe {
            for (id, sample, v) in &input.points {
                let mut index = 0;
                let queue = vst3::ComRef::from_raw(changes.addParameterData(id, &mut index)).unwrap();
                queue.addPoint(*sample, *v, &mut index);
            }
            let mut ins: AudioBusBuffers = std::mem::zeroed();
            ins.numChannels = 2;
            ins.__field0.channelBuffers32 = from_list.as_mut_ptr();
            let mut outs: AudioBusBuffers = std::mem::zeroed();
            outs.numChannels = 2;
            outs.__field0.channelBuffers32 = to_list.as_mut_ptr();
            outs.silenceFlags = 0b11; // hosts hand over what was there before
            let mut d: ProcessData = std::mem::zeroed();
            d.numSamples = frames as i32;
            (d.numInputs, d.inputs) = (self.component.getBusCount(MediaTypes_::kAudio as i32, BusDirections_::kInput as i32), &mut ins);
            (d.numOutputs, d.outputs) = (1, &mut outs);
            d.inputParameterChanges = changes.as_com_ref().unwrap().as_ptr();
            d.outputParameterChanges = out.as_com_ref().unwrap().as_ptr();
            d.inputEvents = events.as_com_ref().unwrap().as_ptr();
            d.processContext = context.as_mut().map_or(std::ptr::null_mut(), |c| c);
            assert_eq!(self.audio.process(&mut d), kResultOk);
            assert_eq!(outs.silenceFlags, 0, "a host may drop sound that is marked as silent");
        }
        (to, out.all())
    }

    pub fn save(&self) -> Vec<u8> {
        let stream = Stream::new(Vec::new(), 100);
        // SAFETY: the stream outlives the call.
        unsafe { assert_eq!(self.component.getState(stream.as_com_ref().unwrap().as_ptr()), kResultOk) };
        let bytes = stream.bytes.borrow().clone();
        bytes
    }

    pub fn restore(&self, bytes: Vec<u8>) -> tresult {
        let stream = Stream::new(bytes, 100);
        // SAFETY: as above.
        unsafe { self.component.setState(stream.as_com_ref().unwrap().as_ptr()) }
    }
}

impl Drop for Loaded {
    fn drop(&mut self) {
        // SAFETY: the last call of a host before it lets go.
        unsafe { self.component.terminate() };
    }
}

/// The next line of this kind. Others are passed over, but no error is.
#[cfg(feature = "padlane")]
pub fn next(host: &mut padlane_link::transcript::FakeHost, ev: &str) -> serde_json::Value {
    loop {
        let line = host.next(std::time::Duration::from_secs(5)).unwrap_or_else(|| panic!("no {ev} came"));
        if line["ev"] == ev {
            return line;
        }
        assert_ne!(line["ev"], "error", "{line}");
    }
}
