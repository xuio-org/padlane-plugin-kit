//! Changes from outside Live have to reach it on the main thread. That needs a running main queue, which the usual
//! test harness doesn't have, so this is a program of its own.
#![allow(non_snake_case)]
#![cfg_attr(not(feature = "padlane"), allow(dead_code))] // then there is nobody who could edit
mod host;
mod probe;
use host::{Input, Library, Loaded};
use probe::*;
use std::ffi::c_void;
use std::sync::Mutex;
use std::time::{Duration, Instant};
use vst3::Steinberg::Vst::*;
use vst3::Steinberg::*;
use vst3::{Class, ComWrapper};

#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    static kCFRunLoopDefaultMode: *const c_void;
    fn CFRunLoopRunInMode(mode: *const c_void, seconds: f64, once: u8) -> i32;
    fn pthread_main_np() -> i32;
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Told {
    Begin(u32),
    Perform(u32, f64),
    End(u32),
    Restart(i32),
    Dirty(TBool),
}
#[derive(Default)]
struct Handler(Mutex<Vec<Told>>);
impl Handler {
    fn add(&self, told: Told) -> tresult {
        // SAFETY: a plain question.
        assert_eq!(unsafe { pthread_main_np() }, 1, "{told:?} beside the main thread");
        self.0.lock().unwrap().push(told);
        kResultOk
    }
    fn take(&self) -> Vec<Told> {
        std::mem::take(&mut *self.0.lock().unwrap())
    }
}
impl Class for Handler {
    type Interfaces = (IComponentHandler,);
}
impl IComponentHandlerTrait for Handler {
    unsafe fn beginEdit(&self, id: ParamID) -> tresult {
        self.add(Told::Begin(id))
    }
    unsafe fn performEdit(&self, id: ParamID, v: ParamValue) -> tresult {
        self.add(Told::Perform(id, v))
    }
    unsafe fn endEdit(&self, id: ParamID) -> tresult {
        self.add(Told::End(id))
    }
    unsafe fn restartComponent(&self, flags: int32) -> tresult {
        self.add(Told::Restart(flags))
    }
}

/// The same for a host that also has the second interface.
#[derive(Default)]
struct Full(Handler);
impl Class for Full {
    type Interfaces = (IComponentHandler, IComponentHandler2);
}
impl IComponentHandlerTrait for Full {
    unsafe fn beginEdit(&self, id: ParamID) -> tresult {
        self.0.beginEdit(id)
    }
    unsafe fn performEdit(&self, id: ParamID, v: ParamValue) -> tresult {
        self.0.performEdit(id, v)
    }
    unsafe fn endEdit(&self, id: ParamID) -> tresult {
        self.0.endEdit(id)
    }
    unsafe fn restartComponent(&self, flags: int32) -> tresult {
        self.0.restartComponent(flags)
    }
}
impl IComponentHandler2Trait for Full {
    unsafe fn setDirty(&self, state: TBool) -> tresult {
        self.0.add(Told::Dirty(state))
    }
    unsafe fn requestOpenEditor(&self, _name: FIDString) -> tresult {
        kNotImplemented
    }
    unsafe fn startGroupEdit(&self) -> tresult {
        kNotImplemented
    }
    unsafe fn finishGroupEdit(&self) -> tresult {
        kNotImplemented
    }
}

/// Lets the main queue work until `n` calls came, and a little longer in case there are too many.
fn wait(handler: &Handler, n: usize) -> Vec<Told> {
    let pump = |seconds| unsafe { CFRunLoopRunInMode(kCFRunLoopDefaultMode, seconds, 0) }; // SAFETY: on the main thread
    let since = Instant::now();
    while handler.0.lock().unwrap().len() < n {
        assert!(since.elapsed() < Duration::from_secs(5), "only {:?}", handler.take());
        pump(0.005);
    }
    pump(0.05);
    handler.take()
}

fn play(plugin: &Loaded, points: &[(ParamID, i32, f64)]) -> f32 {
    plugin.block([&[1.0; 64]; 2], Input { points: points.to_vec(), ..Input::default() }).0[0][63]
}

/// What Live saves but doesn't see as a parameter: it has to hear that there is something to save.
#[cfg(feature = "padlane")]
fn changes_from_padlane(library: &Library, host: &mut padlane_link::transcript::FakeHost, old: &Loaded, old_handler: &Handler) {
    use serde_json::{json, Value as Json};
    let full = ComWrapper::new(Full::default());
    let plugin = library.create();
    // SAFETY: the handler lives longer than the plugin is used.
    unsafe { assert_eq!(plugin.edit.setComponentHandler(full.as_com_ref::<IComponentHandler>().unwrap().as_ptr()), kResultOk) };
    plugin.start(48_000.0, 64);
    let id = |plugin: &Loaded| serde_json::from_slice::<Json>(&plugin.save()).unwrap()["instance"].clone();
    let (new, old) = (id(&plugin), id(old));
    // Padlane Host never speaks to an instance before its hello. The old one came first.
    while host::next(host, "hello")["instance"] != new {}
    for who in [&new, &old] {
        host.send(&json!({"op": "welcome", "instance": who, "host": "test", "status": "active", "why": null})).unwrap();
    }
    let mut ask = |who: &Json, mut msg: Json| {
        msg["id"] = json!(1);
        msg["instance"] = who.clone();
        host.send(&msg).unwrap();
        host::next(host, "ok");
    };

    let edit = json!({"op": "set", "values": {"offset": [0.5]}});
    ask(&new, edit.clone());
    assert_eq!(wait(&full.0, 1), [Told::Dirty(1)], "an edit");
    ask(&new, json!({"op": "call", "command": "move", "args": {}}));
    assert_eq!(wait(&full.0, 1), [Told::Dirty(1)], "a value that a command changes");
    ask(&new, json!({"op": "call", "command": "moveLater", "args": {}}));
    assert_eq!(wait(&full.0, 1), [Told::Dirty(1)], "a value that changes after the command has answered");
    ask(&new, json!({"op": "set_label", "label": "Drums"}));
    assert_eq!(wait(&full.0, 1), [Told::Dirty(1)], "the label");
    // Live hears of a parameter in its own way.
    let gain = plugin.param("gain");
    ask(&new, json!({"op": "set", "values": {"gain": 0.5}}));
    assert_eq!(wait(&full.0, 3), [Told::Begin(gain), Told::Perform(gain, 0.5), Told::End(gain)]);
    // Nobody has to save because the plugin counts something while it plays, or because a state was loaded.
    play(&plugin, &[(plugin.param("go"), 0, COUNT_OWN)]);
    assert_eq!(wait(&full.0, 0), []);
    assert_eq!(plugin.restore(plugin.save()), kResultOk);
    assert_eq!(wait(&full.0, 1), [Told::Restart(RestartFlags_::kParamValuesChanged)]);
    // A host without the interface.
    ask(&old, edit);
    assert_eq!(wait(old_handler, 0), []);
}

fn main() {
    #[cfg(feature = "padlane")]
    let mut host = padlane_link::transcript::FakeHost::new().unwrap();
    // Before the first instance looks for it.
    #[cfg(feature = "padlane")]
    std::env::set_var("PADLANE_PLUGINS_SOCK", host.path());
    let handler = ComWrapper::new(Handler::default());
    let library = Library::inside::<Probe<false>>();
    let make = || {
        let plugin = library.create();
        // SAFETY: the handler lives until the end.
        unsafe { assert_eq!(plugin.edit.setComponentHandler(handler.as_com_ref().unwrap().as_ptr()), kResultOk) };
        plugin.start(48_000.0, 64);
        plugin
    };
    let plugin = make();
    let (go, gain) = (plugin.param("go"), plugin.param("gain"));

    // What Live changes itself is not told to it again.
    play(&plugin, &[(gain, 0, 0.75)]);
    assert_eq!(wait(&handler, 0), []);

    play(&plugin, &[(go, 0, SET_GAIN)]);
    assert_eq!(wait(&handler, 3), [Told::Begin(gain), Told::Perform(gain, 0.25), Told::End(gain)]);
    // Live sends the value back into the next block. That is no new change.
    assert_eq!(play(&plugin, &[(gain, 0, 0.25)]), 0.25);
    assert_eq!(wait(&handler, 0), []);

    // A loaded state: Live reads all values again.
    let state = plugin.save();
    let second = make();
    assert_eq!(second.restore(state), kResultOk);
    assert_eq!(wait(&handler, 1), [Told::Restart(RestartFlags_::kParamValuesChanged)]);
    assert_eq!(second.value(gain), 0.25);

    // Removed while a call to the main thread is waiting: nothing may crash.
    play(&second, &[(gain, 0, 1.0), (go, 0, SET_GAIN)]);
    std::thread::sleep(Duration::from_millis(60));
    drop(second);
    wait(&handler, 0);
    #[cfg(feature = "padlane")]
    changes_from_padlane(&library, &mut host, &plugin, &handler);
    println!("main_thread: ok");
}
