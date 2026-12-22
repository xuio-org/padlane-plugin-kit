//! One instance of the author's plugin: the half that sounds, the half that doesn't, and the thread for the second one.
//!
//! The halves meet in two queues. After a panic the audio thread sends the broken half away and gets a fresh one
//! back; in between the sound goes through unchanged.
use crate::core::{lock, Block, Core, OutCell, Outbox, RawEvent};
use crate::guard::{audio, ffi};
use crate::handles::{Reason, Setup};
use crate::padlane::{Padlane, Post};
use crate::plugin::{Audio, Context, Control, Plugin};
use crate::ring::{ring, Receiver, Sender};
use crate::transport::{HostTime, Transport};
use padlane_model::{Code, PluginError, Value};
use std::cell::RefCell;
use std::sync::atomic::Ordering::*;
use std::sync::{mpsc, Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// How often the control thread looks for something to do.
const TICK: Duration = Duration::from_millis(10);
/// More panics than this within [`REBUILD_TIME`] and the sound stays unchanged until Live switches the plugin on again.
const REBUILDS: usize = 3;
const REBUILD_TIME: Duration = Duration::from_secs(60);

/// How the host wants the sound.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Rate {
    pub sample_rate: f64,
    pub max_block: usize,
    pub offline: bool,
}

/// What belongs to the audio thread.
pub struct Side<P> {
    plugin: Option<Box<P>>,
    fresh: Receiver<Box<P>>,
    broken: Sender<(Box<P>, String)>,
    rate: Rate,
    transport: Transport,
    wet: [Vec<f32>; 2],
    dry: [Vec<f32>; 2],
    pub block: Block,
    pub out: OutCell,
}

impl<P: Plugin> Side<P> {
    /// Before the parameters and notes of a block are put into `block`.
    pub fn begin(&mut self, core: &Core, now: u64, frames: usize) {
        if self.plugin.is_none() {
            self.plugin = self.fresh.pop();
        }
        self.out.get_mut().params.clear();
        self.block.clock.block(now, frames, self.rate.sample_rate);
        self.block.begin(core, frames);
    }

    /// Makes the sound of one block of the host. `input` and `output` say where a piece comes from and goes to, so
    /// that they may be the same memory.
    pub fn run(&mut self, core: &Core, host: &HostTime, frames: usize, mut input: impl FnMut(usize, [&mut [f32]; 2]), mut output: impl FnMut(usize, [&[f32]; 2])) {
        let mut host = *host;
        let mut from = 0;
        while from < frames {
            let len = (frames - from).min(self.rate.max_block);
            let [dry_l, dry_r] = &mut self.dry;
            input(from, [&mut dry_l[..len], &mut dry_r[..len]]);
            let dry = [&self.dry[0][..len], &self.dry[1][..len]];
            self.transport.next_block(&host, len, self.rate.sample_rate);
            host.beats = self.transport.next_beats();
            self.block.piece(core, &self.transport, from, len, self.rate.offline, self.out.get_mut());

            let [left, right] = &mut self.wet;
            let (left, right) = (&mut left[..len], &mut right[..len]);
            left.copy_from_slice(dry[0]);
            right.copy_from_slice(dry[1]);
            let result = match &mut self.plugin {
                None => Ok(()),
                Some(plugin) => {
                    let mut sound = Audio { left, right, dry };
                    let mut ctx = Context {
                        transport: &self.transport,
                        sample_rate: self.rate.sample_rate,
                        offline: self.rate.offline,
                        core,
                        block: &self.block,
                        out: &self.out,
                        from,
                        len,
                    };
                    audio(|| plugin.process(&mut sound, &mut ctx))
                }
            };
            if let Err(text) = result {
                self.wet[0][..len].copy_from_slice(dry[0]);
                self.wet[1][..len].copy_from_slice(dry[1]);
                if let Some(plugin) = self.plugin.take() {
                    // There is one half at a time and room for more, so this never fails. If it did, freeing would
                    // have to happen here.
                    let _ = self.broken.push((plugin, text)).map_err(std::mem::forget);
                }
            }
            output(from, [&self.wet[0][..len], &self.wet[1][..len]]);
            from += len;
        }
        // A block without samples has no piece, and a careless host may name samples after the end.
        self.block.live_holds(core, usize::MAX);
        if frames > 0 {
            self.block.done();
        }
    }
}

/// What belongs to the control thread.
struct Behind<P: Plugin> {
    control: Option<P::Control>,
    fresh: Sender<Box<P>>,
    broken: Receiver<(Box<P>, String)>,
    events: Receiver<RawEvent>,
    /// The last rebuilds after a panic.
    rebuilds: Vec<Instant>,
    /// How the present halves were built.
    built: Rate,
}

/// What the threads beside the sound share.
pub struct Inner<P: Plugin> {
    pub core: Arc<Core>,
    behind: Mutex<Option<Behind<P>>>,
    /// Called on the control thread every tick, to pass changes on to Live.
    tell_live: Box<dyn Fn() + Send + Sync>,
    pub post: Post,
}

pub struct Instance<P: Plugin> {
    pub core: Arc<Core>,
    /// Locked by `process` for a block and by the main thread while it builds. `process` only ever tries.
    pub side: Mutex<Option<Side<P>>>,
    inner: Arc<Inner<P>>,
    rate: Mutex<Rate>,
    /// Dropping the sender ends the thread.
    thread: Mutex<Option<(mpsc::Sender<()>, JoinHandle<()>)>>,
    pub padlane: Arc<Padlane>,
}

impl<P: Plugin> Instance<P> {
    pub fn new(core: Arc<Core>, tell_live: Box<dyn Fn() + Send + Sync>) -> Self {
        let inner = Arc::new(Inner { core: core.clone(), behind: Mutex::new(None), tell_live, post: Post::default() });
        let rate = Mutex::new(Rate { sample_rate: 44100.0, max_block: 1024, offline: false });
        Instance { core, side: Mutex::new(None), inner, rate, thread: Mutex::new(None), padlane: Arc::default() }
    }

    /// The host says how it wants the sound. It counts from the next [`activate`](Self::activate).
    pub fn prepare(&self, rate: Rate) {
        *lock(&self.rate) = rate;
        if !self.core.offline.swap(rate.offline, AcqRel) && rate.offline {
            // Nobody plays while Live exports.
            self.core.store.release_all_remote();
            self.core.store.end_gestures(&self.core.store.open_gestures());
        }
        self.padlane.set_rate(rate);
    }

    /// The window of the author, or the standard one if theirs panics.
    #[cfg(feature = "window")]
    pub fn window(&self) -> crate::window::Window {
        let setup = setup(self.rate(), Reason::First, &self.core);
        self.core.careful("Making the window", || P::window(&setup)).unwrap_or_else(|_| crate::window::Window::standard())
    }

    pub fn rate(&self) -> Rate {
        *lock(&self.rate)
    }

    /// Switches the sound on. The first time, or after a change of the sample rate, the author's code builds here.
    pub fn activate(&self) {
        self.core.was_active.store(true, Release);
        let mut rate = self.rate();
        rate.max_block = rate.max_block.clamp(1, 1 << 16);
        let mut behind = lock(&self.inner.behind);
        let mut side = lock(&self.side);
        if let (Some(b), Some(s)) = (behind.as_mut(), side.as_mut()) {
            b.rebuilds.clear();
            s.plugin = s.plugin.take().or_else(|| s.fresh.pop());
            s.transport = Transport::default();
            s.block.clock.reset();
            let same_rate = b.built.sample_rate == rate.sample_rate;
            if !same_rate || s.plugin.is_none() {
                let reason = if s.plugin.is_some() { Reason::SampleRate } else { Reason::AfterPanic };
                let old = s.plugin.take().zip(b.control.take());
                let built = self.inner.build(rate, reason, old);
                b.built = rate;
                (s.wet, s.dry) = (buffers(rate.max_block), buffers(rate.max_block));
                s.rate = rate;
                (s.plugin, b.control) = built.map_or((None, None), |(p, c)| (Some(Box::new(p)), Some(c)));
            }
            // Otherwise both halves stay as they are, with the block size they know.
            s.rate.offline = rate.offline;
        } else {
            let built = self.inner.build(rate, Reason::First, None);
            // What was loaded or set before is what the plugin starts with.
            self.core.store.tell();
            self.core.take_changed();
            let ((fresh_in, fresh), (broken, broken_out)) = (ring(4), ring(4));
            let (out, events) = Outbox::new();
            let (plugin, control) = built.map_or((None, None), |(p, c)| (Some(Box::new(p)), Some(c)));
            *behind = Some(Behind { control, fresh: fresh_in, broken: broken_out, events, rebuilds: Vec::new(), built: rate });
            *side = Some(Side {
                plugin,
                fresh,
                broken,
                rate,
                transport: Transport::default(),
                wet: buffers(rate.max_block),
                dry: buffers(rate.max_block),
                block: Block::new(&self.core),
                out: RefCell::new(out),
            });
        }
        drop((side, behind));
        self.start_thread();
    }

    fn start_thread(&self) {
        let mut thread = lock(&self.thread);
        if thread.is_none() {
            let (running, stopped) = mpsc::channel::<()>();
            let inner = self.inner.clone();
            let run = move || {
                while stopped.recv_timeout(TICK) == Err(mpsc::RecvTimeoutError::Timeout) {
                    inner.tick();
                }
            };
            match std::thread::Builder::new().name("padlane-control".into()).spawn(run) {
                Ok(handle) => *thread = Some((running, handle)),
                Err(e) => self.core.log(true, format!("The control thread didn't start: {e}")),
            }
        }
    }

    /// Joins the connection to Padlane.
    pub fn join(&self) {
        self.padlane.join(&self.inner, self.rate());
    }

    pub fn load(&self, saved: &str) -> Result<(), PluginError> {
        self.core.load(saved)?;
        self.padlane.loaded();
        Ok(())
    }

    /// Runs a command of the manifest, without a connection.
    #[cfg(test)]
    pub fn call(&self, name: &str, args: &Value) -> Result<Value, PluginError> {
        self.inner.call(name, args)
    }

    /// Leaves Padlane and ends the control thread. Waits for a command that is still running.
    pub fn stop(&self) {
        self.padlane.leave();
        let thread = lock(&self.thread).take();
        if let Some((running, handle)) = thread {
            drop(running);
            let _ = handle.join();
        }
    }
}

impl<P: Plugin> Drop for Instance<P> {
    fn drop(&mut self) {
        self.stop();
        // The author's own cleaning up may panic too, and this runs below C++.
        ffi((), || drop(lock(&self.side).take()));
        ffi((), || drop(lock(&self.inner.behind).take()));
    }
}

fn buffers(frames: usize) -> [Vec<f32>; 2] {
    [vec![0.0; frames], vec![0.0; frames]]
}

fn setup(rate: Rate, reason: Reason, core: &Arc<Core>) -> Setup {
    Setup { sample_rate: rate.sample_rate, max_block: rate.max_block, offline: rate.offline, reason, core: core.clone() }
}

fn not_started() -> PluginError {
    PluginError::new(Code::Busy, "The plugin isn't running yet.")
}

impl<P: Plugin> Inner<P> {
    /// Runs the author's `new` or `rebuild`. `None` after a panic: then the sound goes through unchanged.
    fn build(&self, rate: Rate, reason: Reason, old: Option<(Box<P>, P::Control)>) -> Option<(P, P::Control)> {
        let setup = setup(rate, reason, &self.core);
        let built = self.core.careful("Building the plugin", || match old {
            Some((p, c)) => P::rebuild(*p, c, &setup),
            None => P::new(&setup),
        });
        built.ok()
    }

    #[cfg_attr(not(feature = "padlane"), allow(dead_code))] // then there is nobody who calls
    pub fn call(&self, name: &str, args: &Value) -> Result<Value, PluginError> {
        let Some(command) = self.core.store.manifest().find_command(name) else {
            return Err(PluginError::new(Code::UnknownName, format!("There is no command {name}.")));
        };
        let args = command.check_args(args)?;
        let mut behind = lock(&self.behind);
        let control = behind.as_mut().and_then(|b| b.control.as_mut()).ok_or_else(not_started)?;
        self.core.careful(name, || control.command(name, &args))?
    }

    fn tick(&self) {
        let core = &self.core;
        core.store.tell();
        let changed = core.take_changed();
        if let Some(b) = &mut *lock(&self.behind) {
            while let Some((broken, text)) = b.broken.pop() {
                core.log(true, format!("process panicked: {text}"));
                let _ = core.careful("Dropping the broken half", || drop(broken));
                self.replace(b);
            }
            if let Some(control) = &mut b.control {
                for id in changed {
                    let name = core.store.name(id);
                    let _ = core.careful(name, || control.changed(name));
                }
            }
            while let Some(e) = b.events.pop() {
                core.raw_event(e);
            }
        }
        core.look_at_label();
        (self.tell_live)();
        self.post.send(core);
    }

    /// Builds a new pair after a panic, unless that happened too often.
    fn replace(&self, b: &mut Behind<P>) {
        b.rebuilds.retain(|t| t.elapsed() < REBUILD_TIME);
        if b.rebuilds.len() == REBUILDS {
            self.core.log(true, "Too many panics. The sound goes through unchanged until the plugin is switched on again.".into());
            return;
        }
        b.rebuilds.push(Instant::now());
        let old = b.control.take();
        let _ = self.core.careful("Dropping the old control half", || drop(old));
        if let Some((plugin, control)) = self.build(b.built, Reason::AfterPanic, None) {
            b.control = Some(control);
            // At most one half is on its way, so there is room.
            let _ = b.fresh.push(Box::new(plugin));
        }
    }
}
