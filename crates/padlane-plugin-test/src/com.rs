//! The host's side of the VST3 interfaces: small COM objects that a plugin calls back into.

use std::collections::HashMap;
use std::ffi::{c_char, c_void, CStr, CString};
use std::ptr;
use std::sync::{Mutex, MutexGuard};

use vst3::Steinberg::Vst::IAttributeList_::AttrID;
use vst3::Steinberg::Vst::*;
use vst3::Steinberg::*;
use vst3::{Class, ComWrapper, Interface};

/// Locks even if a panic poisoned the mutex: the data are plain values, so there is nothing to protect.
fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Reads a zero-terminated UTF-16 text from a fixed buffer.
pub fn wide(s: &[TChar]) -> String {
    let end = s.iter().position(|c| *c == 0).unwrap_or(s.len());
    String::from_utf16_lossy(&s[..end])
}

/// Reads a zero-terminated text from a fixed buffer.
pub fn narrow(s: &[c_char]) -> String {
    let bytes: Vec<u8> = s.iter().take_while(|c| **c != 0).map(|c| *c as u8).collect();
    String::from_utf8_lossy(&bytes).into_owned()
}

fn put_wide(s: &str, out: &mut [TChar]) {
    let Some(room) = out.len().checked_sub(1) else { return };
    let mut n = 0;
    for (o, c) in out[..room].iter_mut().zip(s.encode_utf16()) {
        *o = c;
        n += 1;
    }
    out[n] = 0;
}

/// A growing byte stream in memory.
#[derive(Default)]
pub struct Stream(Mutex<(Vec<u8>, usize)>);

impl Stream {
    pub fn new(bytes: Vec<u8>) -> Self {
        Stream(Mutex::new((bytes, 0)))
    }
    pub fn bytes(&self) -> Vec<u8> {
        lock(&self.0).0.clone()
    }
}

impl Class for Stream {
    type Interfaces = (IBStream,);
}

impl IBStreamTrait for Stream {
    unsafe fn read(&self, buffer: *mut c_void, wanted: int32, read: *mut int32) -> tresult {
        if buffer.is_null() || wanted < 0 {
            return kInvalidArgument;
        }
        let mut s = lock(&self.0);
        let n = (wanted as usize).min(s.0.len().saturating_sub(s.1));
        // SAFETY: the plugin promises `wanted` writable bytes, and `n` is at most that and inside our vector.
        ptr::copy_nonoverlapping(s.0.as_ptr().add(s.1.min(s.0.len())), buffer as *mut u8, n);
        s.1 += n;
        if let Some(r) = read.as_mut() {
            *r = n as int32;
        }
        kResultOk
    }
    unsafe fn write(&self, buffer: *mut c_void, count: int32, written: *mut int32) -> tresult {
        if count < 0 || (buffer.is_null() && count > 0) {
            return kInvalidArgument;
        }
        let mut s = lock(&self.0);
        let (at, end) = (s.1, s.1 + count as usize);
        if s.0.len() < end {
            s.0.resize(end, 0);
        }
        // SAFETY: the plugin promises `count` readable bytes; the vector was just made large enough.
        ptr::copy_nonoverlapping(buffer as *const u8, s.0.as_mut_ptr().add(at), count as usize);
        s.1 = end;
        if let Some(w) = written.as_mut() {
            *w = count;
        }
        kResultOk
    }
    unsafe fn seek(&self, pos: int64, mode: int32, result: *mut int64) -> tresult {
        let mut s = lock(&self.0);
        let base = match mode {
            0 => 0,
            1 => s.1 as i64,
            2 => s.0.len() as i64,
            _ => return kInvalidArgument,
        };
        let to = base.saturating_add(pos).clamp(0, s.0.len() as i64);
        s.1 = to as usize;
        if let Some(r) = result.as_mut() {
            *r = to;
        }
        kResultOk
    }
    unsafe fn tell(&self, pos: *mut int64) -> tresult {
        let Some(p) = pos.as_mut() else { return kInvalidArgument };
        *p = lock(&self.0).1 as i64;
        kResultOk
    }
}

/// The values of one parameter within one block: (sample offset, normalized value), in order of time.
pub struct Queue {
    id: ParamID,
    points: Mutex<Vec<(i32, f64)>>,
}

impl Class for Queue {
    type Interfaces = (IParamValueQueue,);
}

impl IParamValueQueueTrait for Queue {
    unsafe fn getParameterId(&self) -> ParamID {
        self.id
    }
    unsafe fn getPointCount(&self) -> int32 {
        lock(&self.points).len() as int32
    }
    unsafe fn getPoint(&self, index: int32, offset: *mut int32, value: *mut ParamValue) -> tresult {
        let points = lock(&self.points);
        let (Some(p), Some(o), Some(v)) = (points.get(index as usize), offset.as_mut(), value.as_mut()) else {
            return kInvalidArgument;
        };
        (*o, *v) = *p;
        kResultOk
    }
    unsafe fn addPoint(&self, offset: int32, value: ParamValue, index: *mut int32) -> tresult {
        let mut points = lock(&self.points);
        points.push((offset, value));
        if let Some(i) = index.as_mut() {
            *i = points.len() as int32 - 1;
        }
        kResultOk
    }
}

/// All parameter changes of one block.
#[derive(Default)]
pub struct ParamChanges(Mutex<Vec<ComWrapper<Queue>>>);

impl ParamChanges {
    pub fn clear(&self) {
        lock(&self.0).clear();
    }
    /// The points of one parameter: sample offset and normalized value.
    pub fn of(&self, id: ParamID) -> Vec<(i32, f64)> {
        lock(&self.0).iter().filter(|q| q.id == id).flat_map(|q| lock(&q.points).clone()).collect()
    }
    /// Adds one point; the points of a parameter must come in order of time.
    pub fn push(&self, id: ParamID, offset: i32, value: f64) {
        let mut all = lock(&self.0);
        match all.iter().find(|q| q.id == id) {
            Some(q) => lock(&q.points).push((offset, value)),
            None => all.push(ComWrapper::new(Queue { id, points: Mutex::new(vec![(offset, value)]) })),
        }
    }
}

impl Class for ParamChanges {
    type Interfaces = (IParameterChanges,);
}

impl IParameterChangesTrait for ParamChanges {
    unsafe fn getParameterCount(&self) -> int32 {
        lock(&self.0).len() as int32
    }
    unsafe fn getParameterData(&self, index: int32) -> *mut IParamValueQueue {
        // The caller doesn't own the pointer (VST3 rule); the list keeps the queue alive for the block.
        lock(&self.0).get(index as usize).and_then(|q| q.as_com_ref::<IParamValueQueue>()).map_or(ptr::null_mut(), |q| q.as_ptr())
    }
    unsafe fn addParameterData(&self, id: *const ParamID, index: *mut int32) -> *mut IParamValueQueue {
        let Some(id) = id.as_ref() else { return ptr::null_mut() };
        let mut all = lock(&self.0);
        let at = all.iter().position(|q| q.id == *id).unwrap_or_else(|| {
            all.push(ComWrapper::new(Queue { id: *id, points: Mutex::default() }));
            all.len() - 1
        });
        if let Some(i) = index.as_mut() {
            *i = at as int32;
        }
        all[at].as_com_ref::<IParamValueQueue>().map_or(ptr::null_mut(), |q| q.as_ptr())
    }
}

/// The notes of one block.
#[derive(Default)]
pub struct Events(Mutex<Vec<Event>>);

impl Events {
    pub fn clear(&self) {
        lock(&self.0).clear();
    }
    pub fn push(&self, e: Event) {
        lock(&self.0).push(e);
    }
}

impl Class for Events {
    type Interfaces = (IEventList,);
}

impl IEventListTrait for Events {
    unsafe fn getEventCount(&self) -> int32 {
        lock(&self.0).len() as int32
    }
    unsafe fn getEvent(&self, index: int32, e: *mut Event) -> tresult {
        let list = lock(&self.0);
        let (Some(from), Some(to)) = (list.get(index as usize), e.as_mut()) else { return kInvalidArgument };
        *to = *from;
        kResultOk
    }
    unsafe fn addEvent(&self, e: *mut Event) -> tresult {
        let Some(e) = e.as_ref() else { return kInvalidArgument };
        self.push(*e);
        kResultOk
    }
}

/// What a plugin told its host through `IComponentHandler`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Edit {
    /// A movement of this parameter begins.
    Begin(u32),
    /// The parameter has this normalized value now.
    Perform(u32, f64),
    /// The movement is over.
    End(u32),
    /// `restartComponent` with these flags, for example because the latency changed.
    Restart(i32),
    /// `setDirty`: something changed that is saved with the set but is no parameter.
    Unsaved,
}

/// Records every edit, and keeps the values that the next block has to bring back to the plugin.
#[derive(Default)]
pub struct Handler {
    edits: Mutex<Vec<Edit>>,
    pending: Mutex<Vec<(u32, f64)>>,
}

impl Handler {
    pub fn edits(&self) -> Vec<Edit> {
        lock(&self.edits).clone()
    }
    pub fn take_pending(&self) -> Vec<(u32, f64)> {
        std::mem::take(&mut lock(&self.pending))
    }
}

impl Class for Handler {
    type Interfaces = (IComponentHandler, IComponentHandler2);
}

impl IComponentHandler2Trait for Handler {
    unsafe fn setDirty(&self, state: TBool) -> tresult {
        if state != 0 {
            lock(&self.edits).push(Edit::Unsaved);
        }
        kResultOk
    }
    unsafe fn requestOpenEditor(&self, _: FIDString) -> tresult {
        kNotImplemented
    }
    unsafe fn startGroupEdit(&self) -> tresult {
        kResultOk
    }
    unsafe fn finishGroupEdit(&self) -> tresult {
        kResultOk
    }
}

impl IComponentHandlerTrait for Handler {
    unsafe fn beginEdit(&self, id: ParamID) -> tresult {
        lock(&self.edits).push(Edit::Begin(id));
        kResultOk
    }
    unsafe fn performEdit(&self, id: ParamID, value: ParamValue) -> tresult {
        lock(&self.edits).push(Edit::Perform(id, value));
        lock(&self.pending).push((id, value));
        kResultOk
    }
    unsafe fn endEdit(&self, id: ParamID) -> tresult {
        lock(&self.edits).push(Edit::End(id));
        kResultOk
    }
    unsafe fn restartComponent(&self, flags: int32) -> tresult {
        lock(&self.edits).push(Edit::Restart(flags));
        kResultOk
    }
}

enum Attr {
    Int(i64),
    Float(f64),
    Text(Vec<TChar>),
    Bytes(Vec<u8>),
}

/// A VST3 attribute list: carries the track name, and the content of messages.
#[derive(Default)]
pub struct Attributes(Mutex<HashMap<CString, Attr>>);

impl Attributes {
    /// The channel (track) information a DAW hands out.
    pub fn track(name: &str, index: i64, colour: u32) -> Self {
        let list = Attributes::default();
        let mut text: Vec<TChar> = name.encode_utf16().collect();
        text.push(0);
        // SAFETY: the keys are constant C strings of the bindings.
        unsafe {
            list.set(ChannelContext::kChannelNameKey, Attr::Text(text));
            list.set(ChannelContext::kChannelNameLengthKey, Attr::Int(name.encode_utf16().count() as i64));
            list.set(ChannelContext::kChannelIndexKey, Attr::Int(index));
            list.set(ChannelContext::kChannelColorKey, Attr::Int(colour as i64));
        }
        list
    }
    unsafe fn set(&self, id: AttrID, v: Attr) -> tresult {
        if id.is_null() {
            return kInvalidArgument;
        }
        lock(&self.0).insert(CStr::from_ptr(id).to_owned(), v);
        kResultOk
    }
    unsafe fn get<T>(&self, id: AttrID, f: impl Fn(&Attr) -> Option<T>) -> Option<T> {
        if id.is_null() {
            return None;
        }
        lock(&self.0).get(CStr::from_ptr(id)).and_then(f)
    }
}

impl Class for Attributes {
    type Interfaces = (IAttributeList,);
}

fn give<T>(value: Option<T>, out: Option<&mut T>) -> tresult {
    match (value, out) {
        (Some(v), Some(o)) => {
            *o = v;
            kResultOk
        }
        _ => kResultFalse,
    }
}

impl IAttributeListTrait for Attributes {
    unsafe fn setInt(&self, id: AttrID, value: int64) -> tresult {
        self.set(id, Attr::Int(value))
    }
    unsafe fn getInt(&self, id: AttrID, value: *mut int64) -> tresult {
        give(self.get(id, |a| if let Attr::Int(v) = a { Some(*v) } else { None }), value.as_mut())
    }
    unsafe fn setFloat(&self, id: AttrID, value: f64) -> tresult {
        self.set(id, Attr::Float(value))
    }
    unsafe fn getFloat(&self, id: AttrID, value: *mut f64) -> tresult {
        give(self.get(id, |a| if let Attr::Float(v) = a { Some(*v) } else { None }), value.as_mut())
    }
    unsafe fn setString(&self, id: AttrID, string: *const TChar) -> tresult {
        if string.is_null() {
            return kInvalidArgument;
        }
        let len = (0..).take_while(|i| *string.add(*i) != 0).count();
        // SAFETY: `len` characters and the closing zero were just read.
        self.set(id, Attr::Text(std::slice::from_raw_parts(string, len + 1).to_vec()))
    }
    unsafe fn getString(&self, id: AttrID, string: *mut TChar, bytes: uint32) -> tresult {
        let Some(text) = self.get(id, |a| if let Attr::Text(t) = a { Some(t.clone()) } else { None }) else {
            return kResultFalse;
        };
        let room = bytes as usize / 2;
        if string.is_null() || room == 0 {
            return kInvalidArgument;
        }
        let n = text.len().min(room);
        ptr::copy_nonoverlapping(text.as_ptr(), string, n);
        *string.add(n - 1) = 0;
        kResultOk
    }
    unsafe fn setBinary(&self, id: AttrID, data: *const c_void, size: uint32) -> tresult {
        if data.is_null() {
            return kInvalidArgument;
        }
        self.set(id, Attr::Bytes(std::slice::from_raw_parts(data as *const u8, size as usize).to_vec()))
    }
    unsafe fn getBinary(&self, id: AttrID, data: *mut *const c_void, size: *mut uint32) -> tresult {
        let found = self.get(id, |a| if let Attr::Bytes(b) = a { Some((b.as_ptr() as *const c_void, b.len() as u32)) } else { None });
        let (Some((p, n)), Some(d), Some(s)) = (found, data.as_mut(), size.as_mut()) else { return kResultFalse };
        (*d, *s) = (p, n);
        kResultOk
    }
}

/// A message between the two halves of a plugin that has a separate controller.
struct Message {
    id: Mutex<CString>,
    attributes: ComWrapper<Attributes>,
}

impl Class for Message {
    type Interfaces = (IMessage,);
}

impl IMessageTrait for Message {
    unsafe fn getMessageID(&self) -> FIDString {
        lock(&self.id).as_ptr()
    }
    unsafe fn setMessageID(&self, id: FIDString) {
        if !id.is_null() {
            *lock(&self.id) = CStr::from_ptr(id).to_owned();
        }
    }
    unsafe fn getAttributes(&self) -> *mut IAttributeList {
        self.attributes.as_com_ref::<IAttributeList>().map_or(ptr::null_mut(), |a| a.as_ptr())
    }
}

/// The host application as the plugin sees it.
pub struct App;

impl Class for App {
    type Interfaces = (IHostApplication,);
}

impl IHostApplicationTrait for App {
    unsafe fn getName(&self, name: *mut String128) -> tresult {
        let Some(name) = name.as_mut() else { return kInvalidArgument };
        put_wide("plugin-test", name);
        kResultOk
    }
    unsafe fn createInstance(&self, cid: *mut TUID, _iid: *mut TUID, obj: *mut *mut c_void) -> tresult {
        let (Some(cid), Some(obj)) = ((cid as *const [u8; 16]).as_ref(), obj.as_mut()) else { return kInvalidArgument };
        *obj = if *cid == IMessage::IID {
            let m = ComWrapper::new(Message { id: Mutex::default(), attributes: ComWrapper::new(Attributes::default()) });
            m.to_com_ptr::<IMessage>().map_or(ptr::null_mut(), |m| m.into_raw() as *mut c_void)
        } else if *cid == IAttributeList::IID {
            let a = ComWrapper::new(Attributes::default());
            a.to_com_ptr::<IAttributeList>().map_or(ptr::null_mut(), |a| a.into_raw() as *mut c_void)
        } else {
            return kNotImplemented;
        };
        kResultOk
    }
}
