//! The plugin as Live sees it: one object that is component, processor and controller, and the factory that makes it.
//!
//! Nothing runs before Live switches the plugin on: no thread, no connection to Padlane. Live makes an object of every
//! plugin while it looks for them.
use crate::clock::now_ns;
use crate::core::{class_id, lock, Core, ParamKind};
use crate::guard::ffi;
use crate::instance::{Instance, Rate, Side};
use crate::plugin::{Note, Plugin};
use crate::text::{copy_cstring, copy_wstring};
use crate::transport::HostTime;
#[cfg(feature = "window")]
use crate::{view::View, window::Hands};
use padlane_model::{Class as Kind, Edit, LiveEdit};
use std::ffi::c_void;
use std::marker::PhantomData;
use std::ptr::null_mut;
use std::sync::atomic::{AtomicBool, Ordering::*};
use std::sync::{Arc, Mutex, TryLockError};
use vst3::Steinberg::Vst::*;
use vst3::Steinberg::*;
use vst3::{Class, ComPtr, ComRef, ComWrapper};

/// The largest saved state that is read. Far above what a plugin should save.
const MAX_STATE: usize = 64 << 20;

/// Live's side of the parameters. Only used on the main thread.
struct Handler(ComPtr<IComponentHandler>);
// SAFETY: the pointer only travels between threads; all calls on it happen on the main thread.
unsafe impl Send for Handler {}

/// Passes changes from outside on to Live.
struct Live {
    core: Arc<Core>,
    handler: Mutex<Option<Handler>>,
    /// All values changed at once: Live has to read them again.
    reload: AtomicBool,
    /// A visit to the main thread is on its way.
    called: AtomicBool,
    /// Live has to hear that there is something to save.
    dirty: AtomicBool,
    /// What Live has to be told, in order.
    edits: Mutex<Vec<LiveEdit>>,
}

impl Live {
    /// From the control thread.
    fn tell(self: &Arc<Self>) {
        let news = {
            let mut edits = lock(&self.edits);
            edits.extend(self.core.store.take_live_edits());
            let dirty = self.core.take_unsaved();
            if dirty {
                self.dirty.store(true, Release);
            }
            self.reload.load(Acquire) || dirty || !edits.is_empty()
        };
        if news && !self.called.swap(true, AcqRel) {
            let me = Arc::into_raw(self.clone()) as *mut c_void;
            // SAFETY: `on_main` takes back the reference that is given away here, and `stay_loaded` keeps its code.
            unsafe { dispatch_async_f(&_dispatch_main_q, me, on_main) };
        }
    }

    /// On the main thread.
    fn deliver(&self) {
        self.called.store(false, Release);
        let edits = std::mem::take(&mut *lock(&self.edits));
        let dirty = self.dirty.swap(false, AcqRel);
        // Cloned, so that Live may call back into us from there.
        let Some(handler) = lock(&self.handler).as_ref().map(|h| h.0.clone()) else {
            return; // nobody to tell; the values themselves are already right
        };
        if self.reload.swap(false, AcqRel) {
            // SAFETY: a valid handler, on the main thread.
            unsafe { handler.restartComponent(RestartFlags_::kParamValuesChanged as i32) };
        }
        if let Some(second) = handler.cast::<IComponentHandler2>().filter(|_| dirty) {
            // SAFETY: as above. Not every host has this interface.
            unsafe { second.setDirty(1) };
        }
        for e in edits {
            let Some(param) = self.core.param_of(e.id) else { continue };
            let vst = self.core.params[param].vst;
            // SAFETY: as above.
            unsafe {
                match e.edit {
                    Edit::Begin => handler.beginEdit(vst),
                    Edit::End => handler.endEdit(vst),
                    Edit::Change(v) => {
                        let v = self.core.store.to_normal(e.id, v);
                        self.core.telling_live(param, v);
                        handler.performEdit(vst, v)
                    }
                }
            };
        }
    }
}

#[repr(C)]
struct Queue {
    _opaque: [u8; 0],
}
extern "C" {
    static _dispatch_main_q: Queue;
    fn dispatch_async_f(queue: *const Queue, context: *mut c_void, work: unsafe extern "C" fn(*mut c_void));
}

unsafe extern "C" fn on_main(live: *mut c_void) {
    // SAFETY: made by `Live::tell` with `Arc::into_raw`, and each call comes once.
    let live = unsafe { Arc::from_raw(live as *const Live) };
    ffi((), || live.deliver());
}

/// Keeps this library in memory for the rest of the program. Otherwise a call that waits on the main thread could
/// find its code gone after the last instance was removed.
fn stay_loaded() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        // SAFETY: plain calls into the system with a pointer to a function of this library and a zeroed result.
        unsafe {
            let mut info: libc::Dl_info = std::mem::zeroed();
            if libc::dladdr(on_main as *const c_void, &mut info) != 0 {
                libc::dlopen(info.dli_fname, libc::RTLD_NOLOAD | libc::RTLD_NODELETE | libc::RTLD_LAZY);
            }
        }
    });
}

/// The object Live talks to.
pub struct Shell<P: Plugin> {
    pub(crate) instance: Instance<P>,
    live: Arc<Live>,
    active: AtomicBool,
}

impl<P: Plugin> Class for Shell<P> {
    type Interfaces = (IComponent, IAudioProcessor, IProcessContextRequirements, IEditController, ChannelContext::IInfoListener);
}

impl<P: Plugin> Shell<P> {
    /// The error says what is wrong with the manifest.
    pub fn new() -> Result<Self, String> {
        let core = Core::new(P::manifest())?;
        let live = Arc::new(Live { core: core.clone(), handler: Mutex::new(None), reload: AtomicBool::new(false), called: AtomicBool::new(false), dirty: AtomicBool::new(false), edits: Mutex::default() });
        let teller = live.clone();
        Ok(Shell { instance: Instance::new(core, Box::new(move || teller.tell())), live, active: AtomicBool::new(false) })
    }

    fn core(&self) -> &Core {
        &self.instance.core
    }
    fn is_instrument(&self) -> bool {
        self.core().store.manifest().class == Kind::Instrument
    }
    fn param(&self, vst: ParamID) -> Option<usize> {
        self.core().param_by_vst(vst)
    }

    unsafe fn sound(&self, side: &mut Side<P>, d: &mut ProcessData) {
        let core = self.core();
        let frames = d.numSamples.max(0) as usize;
        side.begin(core, now_ns(), frames);
        let place = |offset: i32| (offset.max(0) as usize).min(frames.saturating_sub(1));
        if let Some(changes) = ComRef::from_raw(d.inputParameterChanges) {
            for i in 0..changes.getParameterCount() {
                let Some(queue) = ComRef::from_raw(changes.getParameterData(i)) else { continue };
                let points = (0..queue.getPointCount()).filter_map(|k| {
                    let (mut offset, mut v) = (0, 0.0);
                    (queue.getPoint(k, &mut offset, &mut v) == kResultOk).then(|| (place(offset), v))
                });
                side.block.param(core, queue.getParameterId(), points);
            }
        }
        if let Some(events) = ComRef::from_raw(d.inputEvents) {
            for i in 0..events.getEventCount() {
                let mut e: Event = std::mem::zeroed();
                if events.getEvent(i, &mut e) == kResultOk {
                    side.block.note_from(&e, place(e.sampleOffset));
                }
            }
        }
        let host = d.processContext.as_ref().map(host_time).unwrap_or_default();
        let (input, output) = (channels(d.numInputs, d.inputs), channels(d.numOutputs, d.outputs));
        let instrument = self.is_instrument();
        side.run(
            core,
            &host,
            frames,
            |from, piece| {
                for (c, to) in piece.into_iter().enumerate() {
                    // A mono input goes to both sides.
                    let source = if input[c].is_null() { input[0] } else { input[c] };
                    if source.is_null() || instrument {
                        to.fill(0.0);
                    } else {
                        // SAFETY: the host's buffers have `frames` samples; `to` is our own memory.
                        std::ptr::copy_nonoverlapping(source.add(from), to.as_mut_ptr(), to.len());
                    }
                }
            },
            |from, piece| {
                for (c, sound) in piece.into_iter().enumerate().filter(|(c, _)| !output[*c].is_null()) {
                    // SAFETY: as above.
                    std::ptr::copy_nonoverlapping(sound.as_ptr(), output[c].add(from), sound.len());
                }
            },
        );
        if let Some(changes) = ComRef::from_raw(d.outputParameterChanges) {
            for (param, sample, v) in &side.out.get_mut().params {
                let (vst, mut index) = (core.params[*param].vst, 0);
                if let Some(queue) = ComRef::from_raw(changes.addParameterData(&vst, &mut index)) {
                    queue.addPoint(*sample as i32, *v, &mut index);
                }
            }
        }
    }

    /// The sound unchanged, for when there is nobody to ask: before the first start, or while the plugin is built.
    unsafe fn pass(&self, d: &mut ProcessData) {
        let frames = d.numSamples.max(0) as usize;
        let (input, output) = (channels(d.numInputs, d.inputs), channels(d.numOutputs, d.outputs));
        for (from, to) in input.into_iter().zip(output).filter(|(_, to)| !to.is_null() && frames > 0) {
            if from.is_null() || self.is_instrument() {
                std::ptr::write_bytes(to, 0, frames);
            } else {
                std::ptr::copy(from, to, frames);
            }
        }
    }
}

/// Left and right of the first bus; null where there is none.
unsafe fn channels(buses: int32, bus: *mut AudioBusBuffers) -> [*mut f32; 2] {
    let mut out = [null_mut(); 2];
    if let Some(bus) = bus.as_ref().filter(|b| buses > 0 && !b.__field0.channelBuffers32.is_null()) {
        for (c, to) in out.iter_mut().enumerate().take(bus.numChannels.max(0) as usize) {
            *to = *bus.__field0.channelBuffers32.add(c);
        }
    }
    out
}

pub(crate) fn host_time(c: &ProcessContext) -> HostTime {
    use ProcessContext_::StatesAndFlags_::*;
    let has = |flag: u32| c.state & flag != 0;
    let normal = HostTime::default();
    HostTime {
        playing: has(kPlaying as u32),
        tempo: if has(kTempoValid as u32) { c.tempo } else { normal.tempo },
        beats: if has(kProjectTimeMusicValid as u32) { c.projectTimeMusic } else { normal.beats },
        bar_start: has(kBarPositionValid as u32).then_some(c.barPositionMusic),
        signature: if has(kTimeSigValid as u32) { (c.timeSigNumerator.max(1) as u32, c.timeSigDenominator.max(1) as u32) } else { normal.signature },
        // The markers are also there while looping is off.
        cycle: (has(kCycleValid as u32) && has(kCycleActive as u32)).then_some((c.cycleStartMusic, c.cycleEndMusic)),
    }
}

impl crate::core::Block {
    unsafe fn note_from(&mut self, e: &Event, sample: usize) {
        let (on, channel, pitch, velocity) = match e.r#type as u32 {
            t if t == Event_::EventTypes_::kNoteOnEvent as u32 => {
                let n = e.__field0.noteOn;
                (n.velocity > 0.0, n.channel, n.pitch, n.velocity)
            }
            t if t == Event_::EventTypes_::kNoteOffEvent as u32 => {
                let n = e.__field0.noteOff;
                (false, n.channel, n.pitch, n.velocity)
            }
            _ => return,
        };
        self.note(Note { sample, on, pitch: pitch.clamp(0, 127) as u8, velocity, channel: channel.clamp(0, 15) as u8 });
    }
}

impl<P: Plugin> IPluginBaseTrait for Shell<P> {
    unsafe fn initialize(&self, _context: *mut FUnknown) -> tresult {
        kResultOk
    }
    unsafe fn terminate(&self) -> tresult {
        ffi(kInternalError, || {
            self.instance.stop();
            let handler = lock(&self.live.handler).take();
            drop(handler);
            kResultOk
        })
    }
}

impl<P: Plugin> IComponentTrait for Shell<P> {
    unsafe fn getControllerClassId(&self, _class_id: *mut TUID) -> tresult {
        kResultFalse // the controller is this object
    }
    unsafe fn setIoMode(&self, _mode: IoMode) -> tresult {
        kResultOk
    }
    unsafe fn getBusCount(&self, media: MediaType, dir: BusDirection) -> int32 {
        let input = dir == BusDirections_::kInput as BusDirection;
        if media == MediaTypes_::kAudio as MediaType {
            !(input && self.is_instrument()) as int32
        } else {
            (input && self.is_instrument()) as int32
        }
    }
    unsafe fn getBusInfo(&self, media: MediaType, dir: BusDirection, index: int32, bus: *mut BusInfo) -> tresult {
        ffi(kInternalError, || {
            let Some(b) = bus.as_mut().filter(|_| index >= 0 && index < self.getBusCount(media, dir)) else { return kInvalidArgument };
            let audio = media == MediaTypes_::kAudio as MediaType;
            b.mediaType = media;
            b.direction = dir;
            b.busType = BusTypes_::kMain as BusType;
            b.flags = BusInfo_::BusFlags_::kDefaultActive as uint32;
            b.channelCount = if audio { 2 } else { 16 };
            let input = dir == BusDirections_::kInput as BusDirection;
            copy_wstring(if !audio { "Notes" } else if input { "Input" } else { "Output" }, &mut b.name);
            kResultOk
        })
    }
    unsafe fn getRoutingInfo(&self, _in: *mut RoutingInfo, _out: *mut RoutingInfo) -> tresult {
        kNotImplemented
    }
    unsafe fn activateBus(&self, _t: MediaType, _d: BusDirection, _i: int32, _state: TBool) -> tresult {
        kResultOk
    }
    unsafe fn setActive(&self, state: TBool) -> tresult {
        ffi(kInternalError, || {
            if state != 0 {
                stay_loaded();
                self.instance.activate();
                self.instance.join();
            } else {
                self.instance.padlane.leave();
            }
            self.active.store(state != 0, Release);
            kResultOk
        })
    }
    unsafe fn setState(&self, stream: *mut IBStream) -> tresult {
        ffi(kInternalError, || {
            let Some(stream) = ComRef::from_raw(stream) else { return kInvalidArgument };
            let (mut bytes, mut part) = (Vec::new(), [0u8; 4096]);
            loop {
                let mut n = 0;
                if stream.read(part.as_mut_ptr().cast(), part.len() as i32, &mut n) != kResultOk || n <= 0 {
                    break;
                }
                bytes.extend_from_slice(&part[..n as usize]);
                if bytes.len() > MAX_STATE {
                    return kResultFalse;
                }
            }
            match self.instance.load(&String::from_utf8_lossy(&bytes)) {
                Ok(()) => {
                    self.live.reload.store(true, Release);
                    kResultOk
                }
                Err(e) => {
                    self.core().log(true, format!("The saved state can't be read: {e}"));
                    kResultFalse
                }
            }
        })
    }
    unsafe fn getState(&self, stream: *mut IBStream) -> tresult {
        ffi(kInternalError, || {
            let Some(stream) = ComRef::from_raw(stream) else { return kInvalidArgument };
            let mut bytes = self.core().save().into_bytes();
            let mut done = 0;
            while done < bytes.len() {
                let (rest, mut n) = (&mut bytes[done..], 0);
                if stream.write(rest.as_mut_ptr().cast(), rest.len() as i32, &mut n) != kResultOk || n <= 0 {
                    return kResultFalse;
                }
                done += n as usize;
            }
            kResultOk
        })
    }
}

impl<P: Plugin> IAudioProcessorTrait for Shell<P> {
    unsafe fn setBusArrangements(&self, inputs: *mut SpeakerArrangement, ins: int32, outputs: *mut SpeakerArrangement, outs: int32) -> tresult {
        let stereo = |list: *mut SpeakerArrangement| !list.is_null() && *list == SpeakerArr::kStereo;
        let input_fits = if self.is_instrument() { ins == 0 } else { ins == 1 && stereo(inputs) };
        if input_fits && outs == 1 && stereo(outputs) { kResultTrue } else { kResultFalse }
    }
    unsafe fn getBusArrangement(&self, dir: BusDirection, index: int32, arr: *mut SpeakerArrangement) -> tresult {
        if arr.is_null() || index < 0 || index >= self.getBusCount(MediaTypes_::kAudio as MediaType, dir) {
            return kInvalidArgument;
        }
        *arr = SpeakerArr::kStereo;
        kResultOk
    }
    unsafe fn canProcessSampleSize(&self, size: int32) -> tresult {
        if size == SymbolicSampleSizes_::kSample32 as int32 { kResultOk } else { kNotImplemented }
    }
    unsafe fn getLatencySamples(&self) -> uint32 {
        ffi(0, || P::latency(self.instance.rate().sample_rate))
    }
    unsafe fn setupProcessing(&self, setup: *mut ProcessSetup) -> tresult {
        ffi(kInternalError, || {
            let Some(s) = setup.as_ref() else { return kInvalidArgument };
            if s.symbolicSampleSize != SymbolicSampleSizes_::kSample32 as int32 || s.sampleRate.is_nan() || s.sampleRate <= 0.0 {
                return kResultFalse;
            }
            let offline = s.processMode == ProcessModes_::kOffline as int32;
            self.instance.prepare(Rate { sample_rate: s.sampleRate, max_block: s.maxSamplesPerBlock.max(1) as usize, offline });
            kResultOk
        })
    }
    unsafe fn setProcessing(&self, _state: TBool) -> tresult {
        kResultOk
    }
    unsafe fn process(&self, data: *mut ProcessData) -> tresult {
        let Some(d) = data.as_mut() else { return kInvalidArgument };
        ffi(kInternalError, || {
            // The lock is only taken while the main thread builds, and hosts don't do both at once. If one does,
            // this block goes through unchanged instead of waiting.
            let side = match self.instance.side.try_lock() {
                Ok(side) => Some(side),
                Err(TryLockError::Poisoned(e)) => Some(e.into_inner()),
                Err(TryLockError::WouldBlock) => None,
            };
            match side {
                Some(mut side) if side.is_some() => self.sound(side.as_mut().expect("just checked"), d),
                _ => self.pass(d),
            }
            // Never marked as silent, also when it is: that is always allowed. What the host left here could be wrong.
            if let Some(bus) = d.outputs.as_mut().filter(|_| d.numOutputs > 0) {
                bus.silenceFlags = 0;
            }
            kResultOk
        })
    }
    unsafe fn getTailSamples(&self) -> uint32 {
        // The plugin may play something long after the input went silent, so the host must not put it to sleep.
        kInfiniteTail
    }
}

impl<P: Plugin> IProcessContextRequirementsTrait for Shell<P> {
    unsafe fn getProcessContextRequirements(&self) -> uint32 {
        use IProcessContextRequirements_::Flags_::*;
        (kNeedTempo | kNeedProjectTimeMusic | kNeedBarPositionMusic | kNeedTimeSignature | kNeedTransportState | kNeedCycleMusic) as uint32
    }
}

impl<P: Plugin> IEditControllerTrait for Shell<P> {
    unsafe fn setComponentState(&self, _state: *mut IBStream) -> tresult {
        kResultOk // the component is this object and has it already
    }
    unsafe fn setState(&self, _state: *mut IBStream) -> tresult {
        kResultOk
    }
    unsafe fn getState(&self, _state: *mut IBStream) -> tresult {
        kResultOk
    }
    unsafe fn getParameterCount(&self) -> int32 {
        self.core().params.len() as int32
    }
    unsafe fn getParameterInfo(&self, index: int32, info: *mut ParameterInfo) -> tresult {
        ffi(kInternalError, || {
            let Some(i) = info.as_mut() else { return kInvalidArgument };
            let Some(p) = usize::try_from(index).ok().and_then(|n| self.core().params.get(n)) else { return kInvalidArgument };
            i.id = p.vst;
            copy_wstring(&p.title, &mut i.title);
            copy_wstring(&p.title, &mut i.shortTitle);
            copy_wstring("", &mut i.units); // the text of a value has its unit already
            i.stepCount = p.steps;
            i.defaultNormalizedValue = p.default;
            i.unitId = 0;
            i.flags = ParameterInfo_::ParameterFlags_::kCanAutomate as int32;
            if p.kind == ParamKind::Choice {
                i.flags |= ParameterInfo_::ParameterFlags_::kIsList as int32;
            }
            kResultOk
        })
    }
    unsafe fn getParamStringByValue(&self, id: ParamID, v: ParamValue, string: *mut String128) -> tresult {
        ffi(kInternalError, || {
            let (Some(s), Some(param)) = (string.as_mut(), self.param(id)) else { return kInvalidArgument };
            copy_wstring(&self.core().param_text(param, v), s);
            kResultOk
        })
    }
    unsafe fn getParamValueByString(&self, id: ParamID, string: *mut TChar, out: *mut ParamValue) -> tresult {
        ffi(kInternalError, || {
            let (Some(param), false, Some(out)) = (self.param(id), string.is_null(), out.as_mut()) else { return kInvalidArgument };
            let len = (0..128).take_while(|i| *string.add(*i) != 0).count();
            let text = std::slice::from_raw_parts(string as *const u16, len);
            let Some(v) = self.core().param_from_text(param, text) else { return kResultFalse };
            *out = v;
            kResultOk
        })
    }
    unsafe fn normalizedParamToPlain(&self, id: ParamID, v: ParamValue) -> ParamValue {
        let core = self.core();
        self.param(id).map_or(v, |p| if core.value_type(core.params[p].id).is_some() { core.store.from_normal(core.params[p].id, v) } else { v })
    }
    unsafe fn plainParamToNormalized(&self, id: ParamID, plain: ParamValue) -> ParamValue {
        let core = self.core();
        self.param(id).map_or(plain, |p| if core.value_type(core.params[p].id).is_some() { core.store.to_normal(core.params[p].id, plain) } else { plain })
    }
    unsafe fn getParamNormalized(&self, id: ParamID) -> ParamValue {
        self.param(id).map_or(0.0, |p| self.core().knob_value(p))
    }
    unsafe fn setParamNormalized(&self, id: ParamID, v: ParamValue) -> tresult {
        let Some(param) = self.param(id) else { return kInvalidArgument };
        self.core().knob(param, v, self.active.load(Acquire));
        kResultOk
    }
    unsafe fn setComponentHandler(&self, handler: *mut IComponentHandler) -> tresult {
        ffi(kInternalError, || {
            let new = ComRef::from_raw(handler).map(|h| Handler(h.to_com_ptr()));
            let old = std::mem::replace(&mut *lock(&self.live.handler), new);
            drop(old);
            kResultOk
        })
    }
    #[cfg(not(feature = "window"))]
    unsafe fn createView(&self, _name: FIDString) -> *mut IPlugView {
        null_mut() // Live shows its own controls
    }
    #[cfg(feature = "window")]
    unsafe fn createView(&self, name: FIDString) -> *mut IPlugView {
        if name.is_null() || std::ffi::CStr::from_ptr(name) != std::ffi::CStr::from_ptr(ViewType::kEditor) {
            return null_mut();
        }
        ffi(null_mut(), || {
            let (padlane, live) = (self.instance.padlane.clone(), self.live.clone());
            let hands = Hands::new(self.instance.core.clone(), move || padlane.connection(), move || live.tell());
            let view = View::new(self.instance.window(), hands);
            ComWrapper::new(view).to_com_ptr::<IPlugView>().map_or(null_mut(), ComPtr::into_raw)
        })
    }
}

impl<P: Plugin> ChannelContext::IInfoListenerTrait for Shell<P> {
    unsafe fn setChannelContextInfos(&self, list: *mut IAttributeList) -> tresult {
        ffi(kInternalError, || {
            let mut ok = false;
            self.core().edit_track(|t| ok = t.read(list));
            if ok {
                self.instance.padlane.set_track(self.core().track());
            }
            if ok { kResultOk } else { kInvalidArgument }
        })
    }
}

/// Makes the plugin objects.
struct Factory<P>(PhantomData<fn() -> P>);

impl<P: Plugin> Class for Factory<P> {
    type Interfaces = (IPluginFactory2,);
}

fn cid(kind: &str) -> TUID {
    class_id(kind).map(|b| b as _)
}

impl<P: Plugin> IPluginFactoryTrait for Factory<P> {
    unsafe fn getFactoryInfo(&self, info: *mut PFactoryInfo) -> tresult {
        ffi(kInternalError, || {
            let Some(info) = info.as_mut() else { return kInvalidArgument };
            copy_cstring(P::manifest().vendor.as_deref().unwrap_or(""), &mut info.vendor);
            copy_cstring("", &mut info.url);
            copy_cstring("", &mut info.email);
            info.flags = PFactoryInfo_::FactoryFlags_::kUnicode as int32;
            kResultOk
        })
    }
    unsafe fn countClasses(&self) -> int32 {
        1
    }
    unsafe fn getClassInfo(&self, index: int32, info: *mut PClassInfo) -> tresult {
        ffi(kInternalError, || {
            let Some(i) = info.as_mut().filter(|_| index == 0) else { return kInvalidArgument };
            let m = P::manifest();
            i.cid = cid(&m.kind);
            i.cardinality = PClassInfo_::ClassCardinality_::kManyInstances as int32;
            copy_cstring("Audio Module Class", &mut i.category);
            copy_cstring(&m.name, &mut i.name);
            kResultOk
        })
    }
    unsafe fn createInstance(&self, class: FIDString, iid: FIDString, obj: *mut *mut c_void) -> tresult {
        ffi(kInternalError, || {
            if class.is_null() || iid.is_null() || obj.is_null() {
                return kInvalidArgument;
            }
            *obj = null_mut();
            let m = P::manifest();
            if *(class as *const TUID) != cid(&m.kind) {
                return kInvalidArgument;
            }
            let shell = match Shell::<P>::new() {
                Ok(shell) => shell,
                Err(why) => {
                    eprintln!("{}: the manifest is wrong.\n{why}", m.kind);
                    return kInternalError;
                }
            };
            let Some(shell) = ComWrapper::new(shell).to_com_ptr::<FUnknown>() else { return kInternalError };
            let ptr = shell.as_ptr();
            ((*(*ptr).vtbl).queryInterface)(ptr, iid as *mut TUID, obj)
        })
    }
}

impl<P: Plugin> IPluginFactory2Trait for Factory<P> {
    unsafe fn getClassInfo2(&self, index: int32, info: *mut PClassInfo2) -> tresult {
        ffi(kInternalError, || {
            let Some(i) = info.as_mut().filter(|_| index == 0) else { return kInvalidArgument };
            let m = P::manifest();
            i.cid = cid(&m.kind);
            i.cardinality = PClassInfo_::ClassCardinality_::kManyInstances as int32;
            copy_cstring("Audio Module Class", &mut i.category);
            copy_cstring(&m.name, &mut i.name);
            i.classFlags = 0;
            copy_cstring(if m.class == Kind::Instrument { "Instrument" } else { "Fx" }, &mut i.subCategories);
            copy_cstring(m.vendor.as_deref().unwrap_or(""), &mut i.vendor);
            copy_cstring(&m.version, &mut i.version);
            copy_cstring("VST 3.7.9", &mut i.sdkVersion);
            kResultOk
        })
    }
}

/// For [`export_vst3!`](crate::export_vst3).
#[doc(hidden)]
pub fn factory<P: Plugin>() -> *mut c_void {
    ffi(null_mut(), || ComWrapper::new(Factory::<P>(PhantomData)).to_com_ptr::<IPluginFactory>().map_or(null_mut(), |p| p.into_raw().cast()))
}

/// Makes the library a VST3 plugin. Once per crate: `export_vst3!(MyPlugin);`
#[macro_export]
macro_rules! export_vst3 {
    ($plugin:ty) => {
        /// Ends a debug build when `process` asks for memory.
        #[cfg(debug_assertions)]
        #[global_allocator]
        static PADLANE_ALLOC: $crate::guard::AudioAlloc = $crate::guard::AudioAlloc;

        #[no_mangle]
        pub extern "system" fn GetPluginFactory() -> *mut ::std::ffi::c_void {
            $crate::vst::factory::<$plugin>()
        }
        #[no_mangle]
        pub extern "system" fn bundleEntry(_bundle: *mut ::std::ffi::c_void) -> bool {
            true
        }
        #[no_mangle]
        pub extern "system" fn bundleExit() -> bool {
            true
        }
    };
}
