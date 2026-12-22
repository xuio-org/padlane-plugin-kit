//! Loads a VST3 bundle and drives its instances the way a DAW does.

use std::collections::HashMap;
use std::ffi::{c_char, c_void, CString};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::ptr;
use std::sync::Arc;
use std::time::{Duration, Instant as Clock};

use vst3::Steinberg::Vst::ChannelContext::{IInfoListener, IInfoListenerTrait};
use vst3::Steinberg::Vst::*;
use vst3::Steinberg::*;
use vst3::{ComPtr, ComWrapper, Interface};

use crate::com::{narrow, wide, App, Attributes, Edit, Events, Handler, ParamChanges, Stream};
use crate::{err, system, Result};

/// What [`Instance::tail`] says when the sound never ends by itself.
pub const INFINITE_TAIL: u32 = kInfiniteTail;

/// Output buffers are filled with this before a block, when [`Setup::strict`] is on: a NaN that no
/// calculation produces, so it shows what the plugin left alone.
const UNTOUCHED: u32 = 0x7fc0_dead;
/// Samples behind the end of each output buffer that must stay as they are.
const GUARD: usize = 64;

#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    fn CFURLCreateFromFileSystemRepresentation(alloc: *const c_void, path: *const u8, len: isize, is_dir: u8) -> *const c_void;
    fn CFBundleCreate(alloc: *const c_void, url: *const c_void) -> *const c_void;
    fn CFBundleCopyExecutableURL(bundle: *const c_void) -> *const c_void;
    fn CFURLGetFileSystemRepresentation(url: *const c_void, absolute: u8, out: *mut u8, len: isize) -> u8;
    fn CFRelease(object: *const c_void);
}

/// The loaded code. It is unloaded when the last instance and the host are gone.
/// For a plugin inside this program, `code` and `bundle` are null; for a library without a bundle, `bundle` is null.
pub(crate) struct Module {
    code: *mut c_void,
    bundle: *const c_void,
    factory: Option<ComPtr<IPluginFactory>>,
}

// SAFETY: the pointers are only used while loading and in `drop`; a VST3 factory may be called from any one thread.
unsafe impl Send for Module {}
// SAFETY: see above; `&Module` only reads the factory pointer.
unsafe impl Sync for Module {}

impl Drop for Module {
    fn drop(&mut self) {
        self.factory = None;
        if self.code.is_null() {
            return;
        }
        // SAFETY: nothing of the plugin is in use any more: every instance holds this module alive.
        unsafe {
            if let Some(exit) = symbol::<extern "C" fn() -> bool>(self.code, &["bundleExit", "BundleExit"]) {
                exit();
            }
            libc::dlclose(self.code);
            if !self.bundle.is_null() {
                CFRelease(self.bundle);
            }
        }
    }
}

/// Finds a function under one of its names. The caller must know that `F` is its real type.
unsafe fn symbol<F: Copy>(code: *mut c_void, names: &[&str]) -> Option<F> {
    debug_assert_eq!(std::mem::size_of::<F>(), std::mem::size_of::<*mut c_void>());
    names.iter().find_map(|n| {
        let name = CString::new(*n).ok()?;
        let p = libc::dlsym(code, name.as_ptr());
        (!p.is_null()).then(|| std::mem::transmute_copy(&p))
    })
}

/// One plugin inside a bundle.
#[derive(Debug, Clone)]
pub struct ClassInfo {
    /// The name in the DAW's browser.
    pub name: String,
    /// The maker, if the bundle says so.
    pub vendor: String,
    /// The version, if the bundle says so.
    pub version: String,
    /// For example `Fx|Delay` or `Instrument|Drum`.
    pub categories: String,
    cid: TUID,
}

/// A loaded VST3 bundle.
pub struct Host {
    module: Arc<Module>,
    path: PathBuf,
    classes: Vec<ClassInfo>,
}

impl Host {
    /// Loads a `.vst3` bundle and reads which plugins are in it. No instance is made yet.
    ///
    /// A library as cargo builds it (`target/debug/libmy_plugin.dylib`) works too, for a quick try without a bundle.
    pub fn load(path: impl AsRef<Path>) -> Result<Host> {
        system::stay_alone();
        let path = path.as_ref();
        let shown = path.display();
        let full = path.canonicalize().map_err(|e| err(format!("Can't find {shown}: {e}.")))?;
        // SAFETY: plain CoreFoundation and dlopen calls on checked pointers; the symbols have the types
        // that VST3 defines for macOS bundles.
        unsafe {
            let raw = full.as_os_str().as_bytes();
            if full.is_file() {
                return Host::open(CString::new(raw).map_err(|_| err(format!("{shown} is no usable path.")))?, ptr::null(), full);
            }
            let url = CFURLCreateFromFileSystemRepresentation(ptr::null(), raw.as_ptr(), raw.len() as isize, 1);
            let bundle = if url.is_null() { ptr::null() } else { CFBundleCreate(ptr::null(), url) };
            if !url.is_null() {
                CFRelease(url);
            }
            if bundle.is_null() {
                return Err(err(format!("{shown} is not a bundle.")));
            }
            let mut file = vec![0u8; 4096];
            let exe = CFBundleCopyExecutableURL(bundle);
            let found = !exe.is_null() && CFURLGetFileSystemRepresentation(exe, 1, file.as_mut_ptr(), file.len() as isize) != 0;
            if !exe.is_null() {
                CFRelease(exe);
            }
            if !found {
                CFRelease(bundle);
                return Err(err(format!("{shown} has no program inside (Contents/MacOS, named in Info.plist).")));
            }
            Host::open(std::ffi::CStr::from_ptr(file.as_ptr() as *const c_char).to_owned(), bundle, full)
        }
    }

    /// Loads the code itself. Takes over `bundle`, which is null for a library without one.
    ///
    /// # Safety
    /// `bundle` is null or a CFBundle that the caller owns.
    unsafe fn open(file: CString, bundle: *const c_void, full: PathBuf) -> Result<Host> {
        let shown = full.display();
        // SAFETY: the symbols have the types that VST3 defines for macOS bundles.
        unsafe {
            let code = libc::dlopen(file.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL);
            if code.is_null() {
                let why = std::ffi::CStr::from_ptr(libc::dlerror()).to_string_lossy().into_owned();
                if !bundle.is_null() {
                    CFRelease(bundle);
                }
                return Err(err(format!("{shown} can't be loaded: {why}")));
            }
            let mut module = Module { code, bundle, factory: None };
            if let Some(entry) = symbol::<extern "C" fn(*const c_void) -> bool>(code, &["bundleEntry", "BundleEntry"]) {
                if !entry(bundle) {
                    return Err(err(format!("{shown} refused to start (bundleEntry).")));
                }
            }
            let get = symbol::<extern "C" fn() -> *mut IPluginFactory>(code, &["GetPluginFactory"])
                .ok_or_else(|| err(format!("{shown} is no VST3 plugin: GetPluginFactory is missing.")))?;
            let factory = ComPtr::from_raw(get()).ok_or_else(|| err(format!("{shown} gave no plugin factory.")))?;
            let classes = read_classes(&factory);
            module.factory = Some(factory);
            if classes.is_empty() {
                return Err(err(format!("There is no audio plugin in {shown}.")));
            }
            Ok(Host { module: Arc::new(module), path: full, classes })
        }
    }

    /// The plugin that is part of this program, without building a bundle: for the tests in a plugin's own crate.
    ///
    /// Give it the function `GetPluginFactory` that `export_vst3!` makes:
    /// `Host::inside(GetPluginFactory)`. It must return a VST3 plugin factory or null, as that function does.
    pub fn inside(factory: extern "system" fn() -> *mut c_void) -> Result<Host> {
        system::stay_alone();
        // SAFETY: the function is an entry point of a VST3 plugin (see above), so this is a factory that we own.
        let factory = unsafe { ComPtr::from_raw(factory() as *mut IPluginFactory) }.ok_or_else(|| err("GetPluginFactory gave no plugin factory."))?;
        // SAFETY: a valid factory.
        let classes = unsafe { read_classes(&factory) };
        if classes.is_empty() {
            return Err(err("There is no audio plugin in this program."));
        }
        let module = Module { code: ptr::null_mut(), bundle: ptr::null(), factory: Some(factory) };
        Ok(Host { module: Arc::new(module), path: PathBuf::new(), classes })
    }

    /// The bundle's path. Empty for [`Host::inside`].
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The plugins in the bundle.
    pub fn classes(&self) -> &[ClassInfo] {
        &self.classes
    }

    /// Makes an instance of the first plugin in the bundle. It is not active yet.
    pub fn instance(&self) -> Result<Instance> {
        self.instance_of(None)
    }

    /// Makes an instance of the plugin with this name, or of the first one.
    pub fn instance_of(&self, class: Option<&str>) -> Result<Instance> {
        let info = match class {
            None => &self.classes[0],
            Some(n) => self.classes.iter().find(|c| c.name == n).ok_or_else(|| {
                let all: Vec<_> = self.classes.iter().map(|c| c.name.as_str()).collect();
                err(format!("There is no plugin \"{n}\" in the bundle. It has: {}.", all.join(", ")))
            })?,
        };
        Instance::new(self.module.clone(), info)
    }
}

unsafe fn read_classes(factory: &ComPtr<IPluginFactory>) -> Vec<ClassInfo> {
    let second = factory.cast::<IPluginFactory2>();
    let mut all = Vec::new();
    for i in 0..factory.countClasses() {
        let mut c: PClassInfo = std::mem::zeroed();
        if factory.getClassInfo(i, &mut c) != kResultOk || narrow(&c.category) != "Audio Module Class" {
            continue;
        }
        let mut info = ClassInfo { name: narrow(&c.name), vendor: String::new(), version: String::new(), categories: String::new(), cid: c.cid };
        let mut more: PClassInfo2 = std::mem::zeroed();
        if second.as_ref().is_some_and(|f| f.getClassInfo2(i, &mut more) == kResultOk) {
            (info.vendor, info.version, info.categories) = (narrow(&more.vendor), narrow(&more.version), narrow(&more.subCategories));
        }
        all.push(info);
    }
    all
}

/// One parameter as the DAW sees it.
#[derive(Debug, Clone, PartialEq)]
pub struct Param {
    /// The number the plugin uses for it.
    pub id: u32,
    /// Its name.
    pub name: String,
    /// Its unit, for example `Hz`.
    pub unit: String,
    /// 0 = continuous, 1 = switch, n = n + 1 positions.
    pub steps: i32,
    /// The normalized value (0 to 1) it starts with.
    pub default: f64,
    /// True if the DAW can automate it.
    pub automate: bool,
    /// True if only the plugin changes it.
    pub read_only: bool,
}

/// How an instance is going to be used.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Setup {
    /// Samples per second.
    pub sample_rate: f64,
    /// The largest block that will come.
    pub max_block: usize,
    /// True for an export faster (or slower) than real time.
    pub offline: bool,
    /// Finds output samples that the plugin didn't write, and writing behind the end of the block.
    pub strict: bool,
}

impl Default for Setup {
    fn default() -> Self {
        Setup { sample_rate: 48000.0, max_block: 128, offline: false, strict: false }
    }
}

/// A note that begins or ends within a block.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Note {
    /// Sample position within the block.
    pub offset: usize,
    /// MIDI note number.
    pub pitch: i16,
    /// 0 to 1.
    pub velocity: f32,
    /// True when the key goes down.
    pub on: bool,
}

/// What a DAW hands to a plugin for one block.
#[derive(Default)]
pub struct Block<'a> {
    /// Number of samples.
    pub frames: usize,
    /// One slice per input channel; missing channels are silent.
    pub input: &'a [&'a [f32]],
    /// (parameter id, sample offset, normalized value), in order of time.
    pub params: &'a [(u32, usize, f64)],
    /// Notes, in order of time.
    pub notes: &'a [Note],
    /// Tempo and song position; `None` = the DAW says nothing.
    pub context: Option<ProcessContext>,
}

/// The saved state of an instance, as it would be stored in a set.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct State {
    /// The bytes of the audio part.
    pub component: Vec<u8>,
    /// The bytes of the controller part.
    pub controller: Vec<u8>,
}

/// The buffers of one direction (all inputs or all outputs).
#[derive(Default)]
struct Buses {
    samples: Vec<Vec<f32>>,
    pointers: Vec<*mut f32>,
    /// Channels per bus.
    counts: Vec<usize>,
    buses: Vec<AudioBusBuffers>,
}

impl Buses {
    fn new(counts: Vec<usize>, frames: usize) -> Self {
        let n = counts.iter().sum();
        Buses { samples: vec![vec![0.0; frames + GUARD]; n], pointers: vec![ptr::null_mut(); n], counts, buses: Vec::new() }
    }
    /// Sets all pointers again: a plugin may change them.
    fn refresh(&mut self) {
        for (p, s) in self.pointers.iter_mut().zip(&mut self.samples) {
            *p = s.as_mut_ptr();
        }
        self.buses.clear();
        let mut at = 0;
        for n in &self.counts {
            // SAFETY: a zeroed bus is valid; the pointer list has `n` entries from `at` on.
            unsafe {
                let mut b: AudioBusBuffers = std::mem::zeroed();
                b.numChannels = *n as i32;
                b.__field0.channelBuffers32 = self.pointers.as_mut_ptr().add(at);
                self.buses.push(b);
            }
            at += n;
        }
    }
}

/// One plugin instance.
pub struct Instance {
    component: ComPtr<IComponent>,
    processor: ComPtr<IAudioProcessor>,
    controller: Option<ComPtr<IEditController>>,
    /// Both halves know each other through these, if the controller is an object of its own.
    link: Option<(ComPtr<IConnectionPoint>, ComPtr<IConnectionPoint>)>,
    separate: bool,
    handler: ComWrapper<Handler>,
    in_params: ComWrapper<ParamChanges>,
    out_params: ComWrapper<ParamChanges>,
    in_events: ComWrapper<Events>,
    out_events: ComWrapper<Events>,
    input: Buses,
    output: Buses,
    params: Vec<Param>,
    by_name: HashMap<String, usize>,
    setup: Setup,
    active: bool,
    frames: usize,
    _app: ComWrapper<App>,
    // Last, so that the code stays loaded until everything above is released.
    _module: Arc<Module>,
}

// SAFETY: a VST3 instance may move to another thread, as long as only one thread uses it at a time. `&mut self`
// and ownership guarantee that here.
unsafe impl Send for Instance {}

impl Instance {
    pub(crate) fn controller(&self) -> Option<&ComPtr<IEditController>> {
        self.controller.as_ref()
    }
    pub(crate) fn module(&self) -> Arc<Module> {
        self._module.clone()
    }

    fn new(module: Arc<Module>, info: &ClassInfo) -> Result<Instance> {
        let name = &info.name;
        // SAFETY: all calls follow the order of the VST3 workflow; every pointer comes from the plugin's own
        // queryInterface, or is checked by ComPtr.
        unsafe {
            let factory = module.factory.as_ref().ok_or_else(|| err("The plugin factory is gone."))?;
            let component: ComPtr<IComponent> = create(factory, &info.cid).ok_or_else(|| err(format!("{name} can't be created.")))?;
            let app = ComWrapper::new(App);
            let context = app.as_com_ref::<IHostApplication>().map_or(ptr::null_mut(), |a| a.as_ptr() as *mut FUnknown);
            if component.initialize(context) != kResultOk {
                return Err(err(format!("{name} refused to initialize.")));
            }
            let processor = component.cast::<IAudioProcessor>().ok_or_else(|| err(format!("{name} can't process audio (no IAudioProcessor).")))?;
            let mut controller = component.cast::<IEditController>();
            let separate = controller.is_none();
            if separate {
                let mut cid: TUID = std::mem::zeroed();
                if component.getControllerClassId(&mut cid) == kResultOk {
                    controller = create(factory, &cid);
                }
                if controller.as_ref().is_some_and(|c| c.initialize(context) != kResultOk) {
                    return Err(err(format!("The controller of {name} refused to initialize.")));
                }
            }
            let handler = ComWrapper::new(Handler::default());
            let mut link = None;
            if let Some(c) = &controller {
                c.setComponentHandler(handler.as_com_ref::<IComponentHandler>().map_or(ptr::null_mut(), |h| h.as_ptr()));
                if separate {
                    if let (Some(a), Some(b)) = (component.cast::<IConnectionPoint>(), c.cast::<IConnectionPoint>()) {
                        a.connect(b.as_ptr());
                        b.connect(a.as_ptr());
                        link = Some((a, b));
                    }
                    let s = ComWrapper::new(Stream::default());
                    let p = s.as_com_ref::<IBStream>().map_or(ptr::null_mut(), |s| s.as_ptr());
                    if component.getState(p) == kResultOk {
                        s.seek(0, 0, ptr::null_mut());
                        c.setComponentState(p);
                    }
                }
            }
            let mut me = Instance {
                component,
                processor,
                controller,
                link,
                separate,
                handler,
                in_params: ComWrapper::new(ParamChanges::default()),
                out_params: ComWrapper::new(ParamChanges::default()),
                in_events: ComWrapper::new(Events::default()),
                out_events: ComWrapper::new(Events::default()),
                input: Buses::default(),
                output: Buses::default(),
                params: Vec::new(),
                by_name: HashMap::new(),
                setup: Setup::default(),
                active: false,
                frames: 0,
                _app: app,
                _module: module,
            };
            me.read_params();
            Ok(me)
        }
    }

    unsafe fn read_params(&mut self) {
        let Some(c) = &self.controller else { return };
        for i in 0..c.getParameterCount() {
            let mut p: ParameterInfo = std::mem::zeroed();
            if c.getParameterInfo(i, &mut p) != kResultOk {
                continue;
            }
            let flag = |f| p.flags & f != 0;
            self.params.push(Param {
                id: p.id,
                name: wide(&p.title),
                unit: wide(&p.units),
                steps: p.stepCount,
                default: p.defaultNormalizedValue,
                automate: flag(ParameterInfo_::ParameterFlags_::kCanAutomate),
                read_only: flag(ParameterInfo_::ParameterFlags_::kIsReadOnly),
            });
        }
        for (i, p) in self.params.iter().enumerate() {
            self.by_name.entry(p.name.to_lowercase()).or_insert(i);
        }
    }

    /// All parameters, in the plugin's order.
    pub fn params(&self) -> &[Param] {
        &self.params
    }

    /// The parameter with this name; upper and lower case don't matter.
    pub fn param(&self, name: &str) -> Result<&Param> {
        self.by_name.get(&name.to_lowercase()).map(|i| &self.params[*i]).ok_or_else(|| {
            let all: Vec<_> = self.params.iter().map(|p| p.name.as_str()).collect();
            err(format!("There is no parameter \"{name}\". The plugin has: {}.", if all.is_empty() { "none".into() } else { all.join(", ") }))
        })
    }

    /// The normalized value of a parameter, as the plugin's controller knows it.
    pub fn value(&self, id: u32) -> f64 {
        // SAFETY: a plain call on a live object; the same holds for the calls below.
        self.controller.as_ref().map_or(0.0, |c| unsafe { c.getParamNormalized(id) })
    }

    /// Tells the controller a normalized value. The audio side gets it with [`Block::params`].
    pub fn show_value(&self, id: u32, value: f64) {
        if let Some(c) = &self.controller {
            // SAFETY: see `value`.
            unsafe { c.setParamNormalized(id, value) };
        }
    }

    /// Converts a real value ("440 Hz") to a normalized one (0 to 1).
    pub fn normalized(&self, id: u32, plain: f64) -> f64 {
        // SAFETY: see `value`.
        self.controller.as_ref().map_or(plain, |c| unsafe { c.plainParamToNormalized(id, plain) })
    }

    /// The text that the plugin shows for a normalized value.
    pub fn text(&self, id: u32, value: f64) -> String {
        let mut s: String128 = [0; 128];
        match &self.controller {
            // SAFETY: the plugin writes at most the 128 characters that VST3 fixes.
            Some(c) if unsafe { c.getParamStringByValue(id, value, &mut s) } == kResultOk => wide(&s),
            _ => String::new(),
        }
    }

    /// Everything the plugin told its host so far: movements of its own controls, restarts.
    pub fn edits(&self) -> Vec<Edit> {
        self.handler.edits()
    }

    /// Number of audio channels as (inputs, outputs). Known after [`Instance::activate`].
    pub fn channels(&self) -> (usize, usize) {
        (self.input.samples.len(), self.output.samples.len())
    }

    /// True if the plugin takes notes.
    pub fn takes_notes(&self) -> bool {
        // SAFETY: see `value`.
        unsafe { self.component.getBusCount(MediaTypes_::kEvent as i32, BusDirections_::kInput as i32) > 0 }
    }

    /// Prepares for processing and switches the plugin on. An active instance is switched off first.
    pub fn activate(&mut self, setup: &Setup) -> Result<()> {
        self.deactivate();
        let mode = if setup.offline { ProcessModes_::kOffline } else { ProcessModes_::kRealtime };
        let mut s = ProcessSetup {
            processMode: mode as i32,
            symbolicSampleSize: SymbolicSampleSizes_::kSample32 as i32,
            maxSamplesPerBlock: setup.max_block as i32,
            sampleRate: setup.sample_rate,
        };
        // SAFETY: the VST3 workflow: arrangement and setup while inactive, then buses on, then active.
        unsafe {
            let (audio, notes) = (MediaTypes_::kAudio as i32, MediaTypes_::kEvent as i32);
            let (from, to) = (BusDirections_::kInput as i32, BusDirections_::kOutput as i32);
            let arrangement = |dir| -> Vec<SpeakerArrangement> {
                (0..self.component.getBusCount(audio, dir))
                    .map(|i| {
                        let mut a = SpeakerArr::kStereo;
                        if i > 0 {
                            self.processor.getBusArrangement(dir, i, &mut a);
                        }
                        a
                    })
                    .collect()
            };
            let (mut a, mut b) = (arrangement(from), arrangement(to));
            // A refusal is fine: then the plugin keeps its own number of channels, which is read below.
            self.processor.setBusArrangements(a.as_mut_ptr(), a.len() as i32, b.as_mut_ptr(), b.len() as i32);
            if self.processor.setupProcessing(&mut s) != kResultOk {
                return Err(err(format!("The plugin refuses {} Hz with blocks of {}.", setup.sample_rate, setup.max_block)));
            }
            let counts = |dir| -> Vec<usize> {
                (0..self.component.getBusCount(audio, dir))
                    .map(|i| {
                        let mut info: BusInfo = std::mem::zeroed();
                        self.component.getBusInfo(audio, dir, i, &mut info);
                        info.channelCount.max(0) as usize
                    })
                    .collect()
            };
            self.input = Buses::new(counts(from), setup.max_block);
            self.output = Buses::new(counts(to), setup.max_block);
            for (kind, dir) in [(audio, from), (audio, to), (notes, from), (notes, to)] {
                for i in 0..self.component.getBusCount(kind, dir) {
                    self.component.activateBus(kind, dir, i, 1);
                }
            }
            if self.component.setActive(1) != kResultOk {
                return Err(err("The plugin refuses to become active."));
            }
            self.active = true;
            // Many plugins answer "not implemented" here, and that is allowed.
            self.processor.setProcessing(1);
        }
        self.setup = *setup;
        Ok(())
    }

    /// Switches the plugin off.
    pub fn deactivate(&mut self) {
        if std::mem::take(&mut self.active) {
            // SAFETY: the reverse order of `activate`.
            unsafe {
                self.processor.setProcessing(0);
                self.component.setActive(0);
            }
        }
    }

    /// Delay of the plugin in samples.
    pub fn latency(&self) -> u32 {
        // SAFETY: see `value`.
        unsafe { self.processor.getLatencySamples() }
    }

    /// How long the plugin sounds on after its input ends, in samples; may be [`INFINITE_TAIL`].
    pub fn tail(&self) -> u32 {
        // SAFETY: see `value`.
        unsafe { self.processor.getTailSamples() }
    }

    /// Tells the plugin on which track it is. False if it doesn't want to know.
    pub fn set_track(&mut self, name: &str, index: i64, colour: u32) -> bool {
        let list = ComWrapper::new(Attributes::track(name, index, colour));
        let listener = self.controller.as_ref().and_then(|c| c.cast::<IInfoListener>());
        match (listener, list.as_com_ref::<IAttributeList>()) {
            // SAFETY: the list lives longer than the call.
            (Some(l), Some(a)) => unsafe { l.setChannelContextInfos(a.as_ptr()) == kResultOk },
            _ => false,
        }
    }

    /// Saves the state, as the DAW does for its set.
    pub fn save(&self) -> Result<State> {
        let component = ComWrapper::new(Stream::default());
        let controller = ComWrapper::new(Stream::default());
        let raw = |s: &ComWrapper<Stream>| s.as_com_ref::<IBStream>().map_or(ptr::null_mut(), |s| s.as_ptr());
        // SAFETY: the streams live longer than the calls.
        unsafe {
            if self.component.getState(raw(&component)) != kResultOk {
                return Err(err("The plugin can't save its state."));
            }
            if let (true, Some(c)) = (self.separate, &self.controller) {
                // A controller without a state of its own answers "not implemented".
                c.getState(raw(&controller));
            }
        }
        Ok(State { component: component.bytes(), controller: controller.bytes() })
    }

    /// Loads a state that [`Instance::save`] gave.
    pub fn restore(&mut self, state: &State) -> Result<()> {
        let stream = |b: &Vec<u8>| ComWrapper::new(Stream::new(b.clone()));
        let raw = |s: &ComWrapper<Stream>| s.as_com_ref::<IBStream>().map_or(ptr::null_mut(), |s| s.as_ptr());
        let (a, b, c) = (stream(&state.component), stream(&state.component), stream(&state.controller));
        // SAFETY: the streams live longer than the calls.
        unsafe {
            if self.component.setState(raw(&a)) != kResultOk {
                return Err(err("The plugin refuses the state that it saved."));
            }
            if let Some(ctl) = &self.controller {
                ctl.setComponentState(raw(&b));
                if self.separate && !state.controller.is_empty() {
                    ctl.setState(raw(&c));
                }
            }
        }
        Ok(())
    }

    /// Lets the plugin process one block and says how long it took. The sound is in [`Instance::output`].
    pub fn process(&mut self, block: &Block) -> Result<Duration> {
        let n = block.frames;
        if !self.active || n > self.setup.max_block {
            return Err(err(format!("A block of {n} samples doesn't fit: activate the instance with a max_block that is large enough.")));
        }
        self.frames = n;
        for (c, ch) in self.input.samples.iter_mut().enumerate() {
            match block.input.get(c) {
                Some(from) if from.len() >= n => ch[..n].copy_from_slice(&from[..n]),
                _ => ch[..n].fill(0.0),
            }
        }
        let fill = if self.setup.strict { f32::from_bits(UNTOUCHED) } else { 0.0 };
        self.output.samples.iter_mut().for_each(|ch| ch.fill(fill));
        self.input.refresh();
        self.output.refresh();
        self.in_params.clear();
        self.out_params.clear();
        self.in_events.clear();
        self.out_events.clear();
        // What the plugin's own window changed goes to the audio side by way of the host.
        for (id, v) in self.handler.take_pending() {
            self.in_params.push(id, 0, v);
        }
        for (id, offset, v) in block.params {
            self.in_params.push(*id, *offset as i32, *v);
        }
        for note in block.notes {
            self.in_events.push(event(note));
        }
        let mut context = block.context;
        let mode = if self.setup.offline { ProcessModes_::kOffline } else { ProcessModes_::kRealtime };
        let list = |b: &mut Buses| if b.buses.is_empty() { ptr::null_mut() } else { b.buses.as_mut_ptr() };
        let changes = |c: &ComWrapper<ParamChanges>| c.as_com_ref::<IParameterChanges>().map_or(ptr::null_mut(), |c| c.as_ptr());
        let events = |e: &ComWrapper<Events>| e.as_com_ref::<IEventList>().map_or(ptr::null_mut(), |e| e.as_ptr());
        let mut data = ProcessData {
            processMode: mode as i32,
            symbolicSampleSize: SymbolicSampleSizes_::kSample32 as i32,
            numSamples: n as i32,
            numInputs: self.input.buses.len() as i32,
            numOutputs: self.output.buses.len() as i32,
            inputs: list(&mut self.input),
            outputs: list(&mut self.output),
            inputParameterChanges: changes(&self.in_params),
            outputParameterChanges: changes(&self.out_params),
            inputEvents: events(&self.in_events),
            outputEvents: events(&self.out_events),
            processContext: context.as_mut().map_or(ptr::null_mut(), |c| c as *mut _),
        };
        let start = Clock::now();
        // SAFETY: every pointer in `data` is alive until the call returns, with room for `n` samples and more.
        let answer = unsafe { self.processor.process(&mut data) };
        let took = start.elapsed();
        if answer != kResultOk {
            return Err(err(format!("process() answered with the error {answer}.")));
        }
        if self.setup.strict {
            self.check_buffers(n)?;
        }
        Ok(took)
    }

    fn check_buffers(&self, n: usize) -> Result<()> {
        for (c, ch) in self.output.samples.iter().enumerate() {
            let left = ch[..n].iter().filter(|x| x.to_bits() == UNTOUCHED).count();
            if left > 0 {
                return Err(err(format!("The plugin left {left} of {n} samples of output channel {} unwritten. A DAW would play what was there before.", c + 1)));
            }
            if ch[n..].iter().any(|x| x.to_bits() != UNTOUCHED) {
                return Err(err(format!("The plugin wrote behind the end of the block of {n} samples in output channel {}.", c + 1)));
            }
        }
        Ok(())
    }

    /// What the plugin told the DAW about a parameter in the last block: sample and normalized value.
    pub fn told(&self, id: u32) -> Vec<(i32, f64)> {
        self.out_params.of(id)
    }

    /// The sound of the last block, one output channel.
    pub fn output(&self, channel: usize) -> &[f32] {
        &self.output.samples[channel][..self.frames]
    }
}

impl Drop for Instance {
    fn drop(&mut self) {
        self.deactivate();
        // SAFETY: the reverse order of `new`.
        unsafe {
            if let Some((a, b)) = self.link.take() {
                a.disconnect(b.as_ptr());
                b.disconnect(a.as_ptr());
            }
            if let Some(c) = &self.controller {
                c.setComponentHandler(ptr::null_mut());
                if self.separate {
                    c.terminate();
                }
            }
            self.component.terminate();
        }
    }
}

fn event(note: &Note) -> Event {
    // SAFETY: zeros are valid for all these plain structs, and the type says which one is meant.
    unsafe {
        let mut e: Event = std::mem::zeroed();
        e.sampleOffset = note.offset as i32;
        if note.on {
            e.r#type = Event_::EventTypes_::kNoteOnEvent as u16;
            e.__field0.noteOn = NoteOnEvent { channel: 0, pitch: note.pitch, tuning: 0.0, velocity: note.velocity, length: 0, noteId: -1 };
        } else {
            e.r#type = Event_::EventTypes_::kNoteOffEvent as u16;
            e.__field0.noteOff = NoteOffEvent { channel: 0, pitch: note.pitch, velocity: note.velocity, noteId: -1, tuning: 0.0 };
        }
        e
    }
}

unsafe fn create<I: Interface>(factory: &ComPtr<IPluginFactory>, cid: &TUID) -> Option<ComPtr<I>> {
    let mut obj: *mut c_void = ptr::null_mut();
    let iid = &I::IID as *const _ as FIDString;
    if factory.createInstance(cid.as_ptr(), iid, &mut obj) != kResultOk {
        return None;
    }
    ComPtr::from_raw(obj as *mut I)
}
