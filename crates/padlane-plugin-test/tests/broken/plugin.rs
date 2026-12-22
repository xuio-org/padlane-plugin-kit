//! A tiny plugin with one class per fault, so that the tests can prove that each check catches something.
//!
//! The class `Good` has no fault: every check must let it pass. It passes audio through a gain, plays a click
//! when `Click` goes up, and a click on every beat while `Metronome` is on.
#![allow(non_snake_case, clippy::missing_safety_doc)]

use std::ffi::{c_char, c_void};
use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::sync::atomic::{AtomicPtr, AtomicU32, AtomicU64, Ordering::Relaxed};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use vst3::Steinberg::Vst::ChannelContext::*;
use vst3::Steinberg::Vst::*;
use vst3::Steinberg::*;
use vst3::{uid, Class, ComRef, ComWrapper};

const CLASSES: [&str; 26] = [
    "Good", "Late", "ScanThread", "ScanSocket", "LeaksThreads", "LeaksFiles", "Crashes", "Panics", "Hangs", "NaNStays", "NaNPasses",
    "NaNParameter", "Slow", "Waits", "Unwritten", "Overrun", "Forgets", "ForgetsAll", "WrongState", "LeaksMemory", "Refuses", "Delayed", "Halves",
    "LeavesSlowly", "AsksToSave", "AsksHost",
];
const PARAMS: [(&str, f64); 4] = [("Gain", 1.0), ("Click", 0.0), ("Metronome", 0.0), ("Track", 0.0)];

fn class_id(index: usize) -> TUID {
    uid(0x5041444C, 0x54455354, 0x42524F4B, index as u32)
}
const FRONT: usize = 100;

/// `KIND` 0 = audio and controller in one object, 1 = only audio, 2 = only controller.
struct Toy<const KIND: u8> {
    fault: &'static str,
    values: [AtomicU64; 4],
    last: [AtomicU32; 2],
    delay: Mutex<[[f32; 32]; 2]>,
    host: AtomicPtr<FUnknown>,
    handler: AtomicPtr<IComponentHandler>,
    track: Mutex<Vec<u16>>,
    /// Set when the controller half said hello.
    greeted: AtomicU32,
    line: Mutex<Option<UnixStream>>,
}

impl Class for Toy<0> {
    type Interfaces = (IComponent, IAudioProcessor, IEditController, IInfoListener);
}
impl Class for Toy<1> {
    type Interfaces = (IComponent, IAudioProcessor, IConnectionPoint);
}
impl Class for Toy<2> {
    type Interfaces = (IEditController, IConnectionPoint);
}

impl<const KIND: u8> Toy<KIND> {
    fn new(fault: &'static str) -> Self {
        Toy {
            fault,
            values: PARAMS.map(|p| AtomicU64::new(p.1.to_bits())),
            last: Default::default(),
            delay: Mutex::new([[0.0; 32]; 2]),
            host: Default::default(),
            handler: Default::default(),
            track: Default::default(),
            greeted: Default::default(),
            line: Default::default(),
        }
    }
    fn get(&self, i: usize) -> f64 {
        f64::from_bits(self.values[i].load(Relaxed))
    }
    fn is(&self, fault: &str) -> bool {
        self.fault == fault
    }
    /// Connects if there is no connection, says hello and waits for the answer.
    fn ask_host(&self) {
        let mut line = self.line.lock().unwrap();
        if line.is_none() {
            let path = std::env::var_os("PADLANE_PLUGINS_SOCK").unwrap_or_default();
            if let Ok(mut s) = UnixStream::connect(path) {
                let _ = s.write_all(b"{\"ev\":\"hello\",\"instance\":\"a\"}\n");
                let _ = s.read(&mut [0; 1000]);
                *line = Some(s);
            }
        }
    }
}

fn wide(s: &str, out: &mut [TChar]) {
    out.iter_mut().zip(s.encode_utf16().chain([0])).for_each(|(o, c)| *o = c);
}
fn narrow(s: &str, out: &mut [c_char]) {
    out.iter_mut().zip(s.bytes().chain([0])).for_each(|(o, c)| *o = c as c_char);
}

impl<const KIND: u8> IPluginBaseTrait for Toy<KIND> {
    unsafe fn initialize(&self, context: *mut FUnknown) -> tresult {
        self.host.store(context, Relaxed);
        match self.fault {
            "ScanThread" => drop(std::thread::spawn(|| std::thread::sleep(Duration::from_secs(1)))),
            "ScanSocket" => {
                let path = std::env::var_os("PADLANE_PLUGINS_SOCK").unwrap_or_default();
                drop(UnixStream::connect(path));
            }
            "LeaksFiles" => std::mem::forget(std::fs::File::open("/dev/null")),
            "LeaksThreads" => {
                // The thread runs code of the system only, so that it outlives the unloaded plugin.
                let pause: extern "C" fn(*mut c_void) -> *mut c_void = std::mem::transmute(libc::pause as *const c_void);
                let mut t = std::mem::zeroed();
                libc::pthread_create(&mut t, std::ptr::null(), pause, std::ptr::null_mut());
            }
            _ => {}
        }
        kResultOk
    }
    unsafe fn terminate(&self) -> tresult {
        if self.is("LeavesSlowly") {
            std::thread::sleep(Duration::from_millis(80));
        }
        kResultOk
    }
}

impl<const KIND: u8> IComponentTrait for Toy<KIND> {
    unsafe fn getControllerClassId(&self, id: *mut TUID) -> tresult {
        *id = class_id(FRONT);
        kResultOk
    }
    unsafe fn setIoMode(&self, _: IoMode) -> tresult {
        kResultOk
    }
    unsafe fn getBusCount(&self, kind: MediaType, _: BusDirection) -> int32 {
        (kind == MediaTypes_::kAudio as i32) as i32
    }
    unsafe fn getBusInfo(&self, kind: MediaType, dir: BusDirection, _: int32, bus: *mut BusInfo) -> tresult {
        (*bus).mediaType = kind;
        (*bus).direction = dir;
        (*bus).channelCount = 2;
        kResultOk
    }
    unsafe fn getRoutingInfo(&self, _: *mut RoutingInfo, _: *mut RoutingInfo) -> tresult {
        kNotImplemented
    }
    unsafe fn activateBus(&self, _: MediaType, _: BusDirection, _: int32, _: TBool) -> tresult {
        kResultOk
    }
    unsafe fn setActive(&self, _: TBool) -> tresult {
        *self.delay.lock().unwrap() = [[0.0; 32]; 2];
        if !self.is("NaNStays") {
            self.last.iter().for_each(|l| l.store(0, Relaxed));
        }
        kResultOk
    }
    unsafe fn setState(&self, s: *mut IBStream) -> tresult {
        let mut v = [0f64; 3];
        let mut n = 0;
        ComRef::from_raw(s).unwrap().read(v.as_mut_ptr() as *mut c_void, 24, &mut n);
        for (i, x) in v.iter().enumerate() {
            match (self.fault, i) {
                ("ForgetsAll", _) | ("Forgets", 2) => {}
                ("WrongState", 0) => self.values[i].store((x * 0.5).to_bits(), Relaxed),
                _ => self.values[i].store(x.to_bits(), Relaxed),
            }
        }
        if let (true, Some(h)) = (self.is("AsksToSave"), ComRef::from_raw(self.handler.load(Relaxed))) {
            h.cast::<IComponentHandler2>().unwrap().setDirty(1);
        }
        kResultOk
    }
    unsafe fn getState(&self, s: *mut IBStream) -> tresult {
        let v = [self.get(0), self.get(1), self.get(2)];
        ComRef::from_raw(s).unwrap().write(v.as_ptr() as *mut c_void, 24, std::ptr::null_mut())
    }
}

impl<const KIND: u8> IAudioProcessorTrait for Toy<KIND> {
    unsafe fn setBusArrangements(&self, _: *mut SpeakerArrangement, _: int32, _: *mut SpeakerArrangement, _: int32) -> tresult {
        kResultOk
    }
    unsafe fn getBusArrangement(&self, _: BusDirection, _: int32, a: *mut SpeakerArrangement) -> tresult {
        *a = SpeakerArr::kStereo;
        kResultOk
    }
    unsafe fn canProcessSampleSize(&self, _: int32) -> tresult {
        kResultOk
    }
    unsafe fn getLatencySamples(&self) -> uint32 {
        if self.is("Delayed") { 32 } else { self.greeted.load(Relaxed) }
    }
    unsafe fn setupProcessing(&self, _: *mut ProcessSetup) -> tresult {
        kResultOk
    }
    unsafe fn setProcessing(&self, _: TBool) -> tresult {
        kResultOk
    }
    unsafe fn getTailSamples(&self) -> uint32 {
        if self.is("Delayed") { 32 } else { 0 }
    }
    unsafe fn process(&self, data: *mut ProcessData) -> tresult {
        let d = &*data;
        let n = d.numSamples as usize;
        let start = Instant::now();
        let mut clicks = Vec::new();
        if let Some(changes) = ComRef::from_raw(d.inputParameterChanges) {
            for i in 0..changes.getParameterCount() {
                let q = ComRef::from_raw(changes.getParameterData(i)).unwrap();
                for k in 0..q.getPointCount() {
                    let (mut at, mut v) = (0, 0.0);
                    q.getPoint(k, &mut at, &mut v);
                    let id = q.getParameterId() as usize;
                    if id == 1 && v > 0.5 && self.get(1) <= 0.5 {
                        clicks.push(if self.is("Late") { 0 } else { at as usize });
                    }
                    self.values[id].store(v.to_bits(), Relaxed);
                }
            }
        }
        match self.fault {
            "Crashes" if n == 4095 => (8 as *mut u32).write_volatile(1),
            "Panics" if self.get(0) == 0.0 => panic!("the gain is zero"),
            "Hangs" if n == 3001 => std::thread::sleep(Duration::from_secs(1000)),
            "Slow" => while start.elapsed() < Duration::from_millis(3) {},
            "Waits" => std::thread::sleep(Duration::from_millis(3)),
            "Unwritten" if n % 2 == 1 => return kResultOk,
            "LeaksMemory" => std::mem::forget(std::hint::black_box(vec![1u8; 65536])),
            "AsksHost" => self.ask_host(),
            "Refuses" if n == 1 => return kInternalError,
            _ => {}
        }
        if let (Some(c), true) = (d.processContext.as_ref(), self.get(2) > 0.5) {
            let step = c.tempo / 60.0 / c.sampleRate;
            if c.state & ProcessContext_::StatesAndFlags_::kPlaying != 0 {
                let first = ((c.projectTimeMusic - 1e-9).ceil() - c.projectTimeMusic) / step;
                clicks.extend((0..).map(|k| (first + k as f64 / step - 1e-6).ceil().max(0.0) as usize).take_while(|i| *i < n));
            }
        }
        let mut gain = self.get(0) as f32;
        if self.is("NaNParameter") && gain < 0.1 {
            gain = (gain - 0.1).sqrt();
        }
        let ins = std::slice::from_raw_parts((*d.inputs).__field0.channelBuffers32, 2);
        let outs = std::slice::from_raw_parts((*d.outputs).__field0.channelBuffers32, 2);
        let passes = matches!(self.fault, "NaNPasses" | "NaNStays" | "Delayed");
        for c in 0..2 {
            let mut last = f32::from_bits(self.last[c].load(Relaxed));
            for i in 0..n {
                let mut x = *ins[c].add(i);
                if !passes && !x.is_finite() {
                    x = 0.0;
                }
                if self.is("NaNStays") {
                    last = 0.5 * last + 0.5 * x;
                    x = last;
                }
                if self.is("Delayed") {
                    let mut line = self.delay.lock().unwrap();
                    x = std::mem::replace(&mut line[c][0], x);
                    line[c].rotate_left(1);
                }
                *outs[c].add(i) = x * gain + if clicks.contains(&i) { 0.9 } else { 0.0 };
            }
            self.last[c].store(last.to_bits(), Relaxed);
            if self.is("Overrun") {
                *outs[c].add(n) = 0.0;
            }
        }
        kResultOk
    }
}

impl<const KIND: u8> IEditControllerTrait for Toy<KIND> {
    unsafe fn setComponentState(&self, s: *mut IBStream) -> tresult {
        if KIND == 2 { IComponentTrait::setState(self, s) } else { kResultOk }
    }
    unsafe fn setState(&self, _: *mut IBStream) -> tresult {
        kNotImplemented
    }
    unsafe fn getState(&self, _: *mut IBStream) -> tresult {
        kNotImplemented
    }
    unsafe fn getParameterCount(&self) -> int32 {
        PARAMS.len() as i32
    }
    unsafe fn getParameterInfo(&self, i: int32, info: *mut ParameterInfo) -> tresult {
        let (name, default) = PARAMS[i as usize];
        (*info).id = i as u32;
        wide(name, &mut (*info).title);
        (*info).defaultNormalizedValue = default;
        (*info).flags = if name == "Track" { ParameterInfo_::ParameterFlags_::kIsReadOnly } else { ParameterInfo_::ParameterFlags_::kCanAutomate };
        kResultOk
    }
    unsafe fn getParamStringByValue(&self, id: ParamID, v: ParamValue, out: *mut String128) -> tresult {
        if id == 3 {
            wide(&String::from_utf16_lossy(&self.track.lock().unwrap()), &mut *out);
        } else {
            wide(&format!("{:.0} %", v * 100.0), &mut *out);
        }
        kResultOk
    }
    unsafe fn getParamValueByString(&self, _: ParamID, _: *mut TChar, _: *mut ParamValue) -> tresult {
        kNotImplemented
    }
    unsafe fn normalizedParamToPlain(&self, _: ParamID, v: ParamValue) -> ParamValue {
        v * 100.0
    }
    unsafe fn plainParamToNormalized(&self, _: ParamID, v: ParamValue) -> ParamValue {
        v / 100.0
    }
    unsafe fn getParamNormalized(&self, id: ParamID) -> ParamValue {
        self.get(id as usize)
    }
    /// As if the plugin's own window reacted: moving `Track` (which no host does) moves `Gain` to that value.
    unsafe fn setParamNormalized(&self, id: ParamID, v: ParamValue) -> tresult {
        if let (3, Some(h)) = (id, ComRef::from_raw(self.handler.load(Relaxed))) {
            h.beginEdit(0);
            h.performEdit(0, v);
            h.endEdit(0);
        } else {
            // `Click` stays with the audio side, which has to see it go up.
            if id != 1 || KIND == 2 {
                self.values[id as usize].store(v.to_bits(), Relaxed);
            }
        }
        kResultOk
    }
    unsafe fn setComponentHandler(&self, h: *mut IComponentHandler) -> tresult {
        self.handler.store(h, Relaxed);
        kResultOk
    }
    unsafe fn createView(&self, _: FIDString) -> *mut IPlugView {
        std::ptr::null_mut()
    }
}

impl<const KIND: u8> IInfoListenerTrait for Toy<KIND> {
    unsafe fn setChannelContextInfos(&self, list: *mut IAttributeList) -> tresult {
        let mut name: String128 = [0; 128];
        ComRef::from_raw(list).unwrap().getString(kChannelNameKey, name.as_mut_ptr(), 256);
        *self.track.lock().unwrap() = name.iter().copied().take_while(|c| *c != 0).collect();
        kResultOk
    }
}

impl<const KIND: u8> IConnectionPointTrait for Toy<KIND> {
    /// The controller greets the audio half with a message made by the host.
    unsafe fn connect(&self, other: *mut IConnectionPoint) -> tresult {
        if KIND == 2 {
            let app = ComRef::from_raw(self.host.load(Relaxed)).unwrap().cast::<IHostApplication>().unwrap();
            let mut iid: TUID = std::mem::transmute(<IMessage as vst3::Interface>::IID);
            let (mut cid, mut raw) = (iid, std::ptr::null_mut());
            app.createInstance(&mut cid, &mut iid, &mut raw);
            let m = vst3::ComPtr::from_raw(raw as *mut IMessage).unwrap();
            m.setMessageID(c"hello".as_ptr());
            ComRef::from_raw(m.getAttributes()).unwrap().setInt(c"n".as_ptr(), 7);
            ComRef::from_raw(other).unwrap().notify(m.as_ptr());
        }
        kResultOk
    }
    unsafe fn disconnect(&self, _: *mut IConnectionPoint) -> tresult {
        kResultOk
    }
    unsafe fn notify(&self, m: *mut IMessage) -> tresult {
        let mut n = 0;
        ComRef::from_raw(ComRef::from_raw(m).unwrap().getAttributes()).unwrap().getInt(c"n".as_ptr(), &mut n);
        self.greeted.store(n as u32, Relaxed);
        kResultOk
    }
}

struct Factory;

impl Class for Factory {
    type Interfaces = (IPluginFactory,);
}

impl IPluginFactoryTrait for Factory {
    unsafe fn getFactoryInfo(&self, _: *mut PFactoryInfo) -> tresult {
        kResultOk
    }
    unsafe fn countClasses(&self) -> int32 {
        CLASSES.len() as i32
    }
    unsafe fn getClassInfo(&self, i: int32, info: *mut PClassInfo) -> tresult {
        (*info).cid = class_id(i as usize);
        narrow("Audio Module Class", &mut (*info).category);
        narrow(CLASSES[i as usize], &mut (*info).name);
        kResultOk
    }
    unsafe fn createInstance(&self, cid: FIDString, iid: FIDString, obj: *mut *mut c_void) -> tresult {
        let cid = *(cid as *const TUID);
        let made = if cid == class_id(FRONT) {
            ComWrapper::new(Toy::<2>::new("Halves")).to_com_ptr::<FUnknown>()
        } else {
            match CLASSES.iter().enumerate().find(|(i, _)| class_id(*i) == cid) {
                Some((_, &"Halves")) => ComWrapper::new(Toy::<1>::new("Halves")).to_com_ptr::<FUnknown>(),
                Some((_, name)) => ComWrapper::new(Toy::<0>::new(name)).to_com_ptr::<FUnknown>(),
                None => None,
            }
        };
        let Some(made) = made else { return kInvalidArgument };
        let p = made.as_ptr();
        ((*(*p).vtbl).queryInterface)(p, iid as *mut TUID, obj)
    }
}

#[no_mangle]
pub extern "system" fn GetPluginFactory() -> *mut IPluginFactory {
    ComWrapper::new(Factory).to_com_ptr::<IPluginFactory>().unwrap().into_raw()
}
#[no_mangle]
pub extern "system" fn bundleEntry(bundle: *mut c_void) -> bool {
    !bundle.is_null()
}
#[no_mangle]
pub extern "system" fn bundleExit() -> bool {
    true
}
