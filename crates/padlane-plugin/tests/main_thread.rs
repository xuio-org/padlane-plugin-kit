//! Changes from outside Live have to reach it on the main thread. That needs a running main queue, which the usual
//! test harness doesn't have, so this is a program of its own.
#![allow(non_snake_case)]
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

fn main() {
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
    assert_eq!(wait(&handler, 1), [Told::Restart(RestartFlags_::kParamValuesChanged as i32)]);
    assert_eq!(second.value(gain), 0.25);

    // Removed while a call to the main thread is waiting: nothing may crash.
    play(&second, &[(gain, 0, 1.0), (go, 0, SET_GAIN)]);
    std::thread::sleep(Duration::from_millis(60));
    drop(second);
    wait(&handler, 0);
    println!("main_thread: ok");
}
