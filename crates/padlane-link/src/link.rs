//! The public side of the connection, and its two threads.
use crate::core::{Core, Input, Job, MS, SEC};
use crate::lines::Lines;
use crate::{now_ns, sys, Sample};
use padlane_model::{Code, PluginError, Store, Value};
use serde_json::json;
use std::collections::HashSet;
use std::io::{ErrorKind, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::*};
use std::sync::{mpsc, Arc, Mutex, MutexGuard, OnceLock, Weak};
use std::thread::JoinHandle;
use std::time::Duration;

/// Events and logs that may wait for the connection's thread. More are thrown away.
const INBOX: usize = 1024;
/// How long the last instance waits until its `bye` is written.
const GOODBYE: u64 = 100 * MS;
/// First and longest wait before connecting again.
const RETRY: (u64, u64) = (100 * MS, 2 * SEC);

fn lock<T: ?Sized>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// What the connection needs from one instance of a plugin.
///
/// `command` runs on a thread of its own, one command at a time for the whole process. Everything else, and the
/// store's listeners after a change from Padlane, runs on the connection's thread and must be quick.
/// None of it may wait for the host application's main thread: that one waits for both threads when the last
/// instance is removed.
pub trait Endpoint: Send + Sync + 'static {
    fn store(&self) -> &Arc<Store>;

    /// Runs a command. The arguments are checked. A panic becomes the error `panic`.
    fn command(&self, name: &str, args: &Value) -> Result<Value, PluginError>;

    /// The newest value of a stream; asked for at the stream's rate, only while Padlane wants it.
    fn stream(&self, name: &str) -> Option<Sample>;

    /// Padlane starts or stops watching a stream.
    fn stream_wanted(&self, _name: &str, _on: bool) {}

    /// Called once by [`Link::join`], before it returns: keep the sender for events and logs.
    fn joined(&self, _sender: Sender) {}
}

/// The track an instance is on, as far as the host application tells it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Track {
    pub name: Option<String>,
    pub index: Option<i64>,
    /// 0xRRGGBB
    pub colour: Option<u32>,
}

/// What Padlane says about an instance.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum Status {
    /// Not connected, or no answer yet.
    #[default]
    Off,
    /// Somebody has to approve the plugin in Padlane Host. The text says so.
    Waiting(String),
    Active,
    /// Padlane doesn't want this plugin. The text says why.
    Refused(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Level {
    Info,
    Warn,
    Error,
}

impl Level {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Level::Info => "info",
            Level::Warn => "warn",
            Level::Error => "error",
        }
    }
}

/// What may change while an instance is there.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Info {
    pub label: Option<String>,
    pub track: Option<Track>,
    pub sample_rate: f64,
    pub max_block: u32,
    pub offline: bool,
}

/// One instance under one id, shared by its [`Instance`] and the connection's thread.
pub(crate) struct Seat {
    pub id: String,
    pub duplicate: bool,
    pub endpoint: Arc<dyn Endpoint>,
    pub manifest: String,
    pub sha: String,
    info: Mutex<Info>,
    status: Mutex<Status>,
}

impl Seat {
    pub fn info(&self) -> MutexGuard<'_, Info> {
        lock(&self.info)
    }

    /// The connection's thread tells Padlane when it sees the difference.
    pub fn set_label(&self, label: Option<String>) {
        self.endpoint.store().set_extra("label", json!(label));
        self.info().label = label;
    }

    pub fn status(&self) -> Status {
        lock(&self.status).clone()
    }

    pub fn set_status(&self, status: Status) {
        *lock(&self.status) = status;
    }

    #[cfg(test)]
    pub fn for_test(id: &str, endpoint: Arc<dyn Endpoint>) -> Arc<Seat> {
        let manifest = endpoint.store().manifest();
        let info = Info { label: None, track: None, sample_rate: 48000.0, max_block: 512, offline: false };
        let (manifest, sha) = (manifest.to_json(), manifest.sha());
        Arc::new(Seat { id: id.into(), duplicate: false, manifest, sha, endpoint, info: Mutex::new(info), status: Mutex::default() })
    }
}

/// Between the threads of the plugin and the connection's.
struct Hub {
    inbox: Mutex<Vec<Input>>,
    stop: AtomicBool,
    /// The connection's thread was woken and didn't look yet.
    woken: AtomicBool,
    bell: UnixStream,
}

impl Hub {
    fn wake(&self) {
        if !self.woken.swap(true, AcqRel) {
            let _ = (&self.bell).write(&[0]);
        }
    }

    fn send(&self, input: Input) {
        lock(&self.inbox).push(input);
        self.wake();
    }

    fn try_send(&self, input: Input) {
        let mut inbox = lock(&self.inbox);
        if inbox.len() < INBOX {
            inbox.push(input);
            drop(inbox);
            self.wake();
        }
    }
}

/// Sends events and log lines of one instance. Not for the audio thread. Cloning is cheap; when the instance is
/// gone or Padlane isn't there, nothing happens.
#[derive(Clone)]
pub struct Sender {
    hub: Weak<Hub>,
    who: u64,
    store: Weak<Store>,
}

impl Sender {
    /// An event from the manifest. More than 50 per second are left out.
    pub fn event(&self, name: &str, data: impl Into<Value>) -> Result<(), PluginError> {
        let Some(store) = self.store.upgrade() else { return Ok(()) };
        let Some(event) = store.manifest().find_event(name) else {
            return Err(PluginError::new(Code::UnknownName, format!("There is no event \"{name}\".")));
        };
        let data = event.check(&data.into())?;
        self.send(|who| Input::Event(who, name.into(), data));
        Ok(())
    }

    /// A line for the log in Padlane Host. More than 19 per second are left out.
    pub fn log(&self, level: Level, msg: impl Into<String>) {
        self.send(|who| Input::Log(who, level, msg.into()));
    }

    fn send(&self, input: impl FnOnce(u64) -> Input) {
        if let Some(hub) = self.hub.upgrade() {
            hub.try_send(input(self.who));
        }
    }
}

/// The connection of this process to Padlane Host. It exists while there are instances.
#[derive(Clone)]
pub struct Link(Arc<Inner>);

struct Inner {
    path: PathBuf,
    threads: Mutex<Option<Threads>>,
    ids: Mutex<HashSet<String>>,
    next: AtomicU64,
}

struct Threads {
    hub: Arc<Hub>,
    handles: Vec<JoinHandle<()>>,
    instances: usize,
}

impl Link {
    /// The one for plugins.
    pub fn shared() -> &'static Link {
        static LINK: OnceLock<Link> = OnceLock::new();
        LINK.get_or_init(|| {
            let path = std::env::var_os("PADLANE_PLUGINS_SOCK").map(PathBuf::from).unwrap_or_else(|| {
                let home = std::env::var_os("HOME").unwrap_or_default();
                Path::new(&home).join("Library/Application Support/Padlane/plugins.sock")
            });
            Link::new(path)
        })
    }

    /// One of its own, for tests.
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Link(Arc::new(Inner { path: path.into(), threads: Mutex::default(), ids: Mutex::default(), next: AtomicU64::new(1) }))
    }

    /// Call it when the host application activates the instance, never while it only looks at the plugin.
    /// The id and the label come from the saved state, so load that first if there is one. Dropping the result is
    /// the goodbye.
    ///
    /// Fails only if the system gives no more threads or files; the plugin then works without Padlane.
    pub fn join(&self, endpoint: Arc<dyn Endpoint>, track: Option<Track>, sample_rate: f64, max_block: u32) -> std::io::Result<Instance> {
        let store = endpoint.store().clone();
        let mut threads = lock(&self.0.threads);
        if threads.is_none() {
            *threads = Some(start(self.0.path.clone())?);
        }
        let Some(t) = threads.as_mut() else { unreachable!("was just started") };
        t.instances += 1;
        let hub = t.hub.clone();
        drop(threads);

        let saved = store.extra("instance").and_then(|id| Some(id.as_str()?.to_string())).filter(|id| uuid::Uuid::parse_str(id).is_ok());
        let free = saved.clone().filter(|id| lock(&self.0.ids).insert(id.clone()));
        let duplicate = saved.is_some() && free.is_none();
        let id = free.unwrap_or_else(|| {
            let id = uuid::Uuid::new_v4().to_string();
            lock(&self.0.ids).insert(id.clone());
            store.set_extra("instance", json!(id));
            id
        });
        let label = saved_label(&store);
        let who = self.0.next.fetch_add(1, Relaxed);
        let sender = Sender { hub: Arc::downgrade(&hub), who, store: Arc::downgrade(&store) };
        endpoint.joined(sender);
        let bell = Arc::downgrade(&hub);
        store.set_wake(Some(Arc::new(move || {
            if let Some(hub) = bell.upgrade() {
                hub.wake();
            }
        })));
        let info = Info { label, track, sample_rate, max_block, offline: false };
        let manifest = store.manifest();
        let seat = Seat { id, duplicate, manifest: manifest.to_json(), sha: manifest.sha(), endpoint, info: Mutex::new(info), status: Mutex::default() };
        let seat = Arc::new(seat);
        hub.send(Input::Join(who, seat.clone()));
        Ok(Instance { link: self.0.clone(), hub, who, seat })
    }
}

fn saved_label(store: &Store) -> Option<String> {
    let label = store.extra("label")?;
    label.as_str().map(|s| s.chars().take(64).collect())
}

/// One instance of the plugin, as long as the host application keeps it active.
pub struct Instance {
    link: Arc<Inner>,
    hub: Arc<Hub>,
    who: u64,
    seat: Arc<Seat>,
}

impl Instance {
    fn change(&self, f: impl FnOnce(&mut Info)) {
        f(&mut self.seat.info());
        self.hub.wake();
    }

    /// The id under which Padlane knows this instance.
    pub fn id(&self) -> String {
        self.seat.id.clone()
    }

    pub fn status(&self) -> Status {
        self.seat.status()
    }

    pub fn label(&self) -> Option<String> {
        self.seat.info().label.clone()
    }

    /// The name the user gives this instance, at most 64 characters. It is saved with the state.
    pub fn set_label(&self, label: Option<&str>) {
        self.seat.set_label(label.map(|l| l.chars().take(64).collect()));
        self.hub.wake();
    }

    pub fn set_track(&self, track: Option<Track>) {
        self.change(|i| i.track = track);
    }

    pub fn set_audio(&self, sample_rate: f64, max_block: u32) {
        self.change(|i| (i.sample_rate, i.max_block) = (sample_rate, max_block));
    }

    /// Offline rendering starts or ends. When it starts, everything held or moved from Padlane is let go before
    /// this returns.
    pub fn set_offline(&self, on: bool) {
        // First the flag: from then on nobody can press anything.
        let was = std::mem::replace(&mut self.seat.info().offline, on);
        if on && !was {
            self.let_go();
            self.seat.endpoint.store().forget_presses();
        }
        self.hub.wake();
    }

    fn let_go(&self) {
        let store = self.seat.endpoint.store();
        store.release_all_remote();
        store.end_gestures(&store.open_gestures());
    }

    /// Call it after the host application loaded a state into an active instance: the label may be another now. The
    /// id stays, even if the state came from another instance.
    pub fn loaded(&self) {
        let store = self.seat.endpoint.store();
        store.set_extra("instance", json!(self.seat.id));
        self.change(|i| i.label = saved_label(store));
    }
}

impl Drop for Instance {
    fn drop(&mut self) {
        self.seat.endpoint.store().set_wake(None);
        self.let_go();
        self.hub.send(Input::Leave(self.who));
        lock(&self.link.ids).remove(&self.seat.id);
        let mut threads = lock(&self.link.threads);
        let Some(t) = threads.as_mut() else { return };
        t.instances -= 1;
        if t.instances > 0 {
            return;
        }
        // The host application may unload the plugin's code after this, so both threads must be over. The lock
        // stays: a new instance waits for that.
        t.hub.stop.store(true, Release);
        t.hub.woken.store(false, Release);
        t.hub.wake();
        let here = std::thread::current().id();
        for t in threads.take().into_iter().flat_map(|t| t.handles) {
            if t.thread().id() != here {
                let _ = t.join();
            }
        }
    }
}

// ---- threads ----

fn start(path: PathBuf) -> std::io::Result<Threads> {
    let (bell, ear) = UnixStream::pair()?;
    bell.set_nonblocking(true)?;
    ear.set_nonblocking(true)?;
    let hub = Arc::new(Hub { inbox: Mutex::default(), stop: AtomicBool::new(false), woken: AtomicBool::new(false), bell });
    let (jobs, todo) = mpsc::channel::<Job>();
    let done = hub.clone();
    let control = move || {
        for job in todo {
            done.send(Input::Done(job.run()));
        }
    };
    let control = std::thread::Builder::new().name("padlane-control".into()).spawn(control)?;
    let run = Thread { hub: hub.clone(), path, ear, jobs, core: Core::default(), socket: None, retry: RETRY.0, next_try: 0 };
    let link = std::thread::Builder::new().name("padlane-link".into()).spawn(move || run.run())?;
    Ok(Threads { hub, handles: vec![link, control], instances: 0 })
}

struct Socket {
    stream: UnixStream,
    lines: Lines,
    since: u64,
}

struct Thread {
    hub: Arc<Hub>,
    path: PathBuf,
    ear: UnixStream,
    jobs: mpsc::Sender<Job>,
    core: Core,
    socket: Option<Socket>,
    retry: u64,
    next_try: u64,
}

impl Thread {
    fn run(mut self) {
        let mut end = None;
        loop {
            let _ = (&self.ear).read(&mut [0; 64]);
            self.hub.woken.store(false, Release);
            let stop = self.hub.stop.load(Acquire);
            let inbox = std::mem::take(&mut *lock(&self.hub.inbox));
            for input in inbox {
                self.core.input(now_ns(), input);
            }
            if self.socket.is_none() && !stop && !self.core.is_empty() && now_ns() >= self.next_try {
                self.connect();
            }
            let alive = self.read();
            let next = self.core.tick(now_ns());
            for job in self.core.jobs.drain(..) {
                let _ = self.jobs.send(job);
            }
            if !(alive && self.write()) || self.core.out.is_stuck() {
                self.close();
                continue;
            }
            let now = now_ns();
            let waiting = self.core.out.next().is_some();
            let mut until = if self.socket.is_some() || self.core.is_empty() { next } else { self.next_try };
            if stop {
                let end = *end.get_or_insert(now + GOODBYE);
                if self.socket.is_none() || !waiting || now >= end {
                    return;
                }
                until = until.min(end);
            }
            let socket = self.socket.as_ref().map(|s| s.stream.as_raw_fd());
            sys::wait(self.ear.as_raw_fd(), socket, waiting, Duration::from_nanos(until.saturating_sub(now)));
        }
    }

    fn connect(&mut self) {
        let connect = || {
            // Usually Padlane just isn't there: then this is all that happens.
            std::fs::symlink_metadata(&self.path)?;
            let stream = UnixStream::connect(&self.path)?;
            if sys::peer_uid(&stream)? != sys::own_uid() {
                return Err(std::io::Error::from(ErrorKind::PermissionDenied));
            }
            sys::no_sigpipe(&stream);
            stream.set_nonblocking(true)?;
            Ok(stream)
        };
        match connect() {
            Ok(stream) => {
                self.socket = Some(Socket { stream, lines: Lines::default(), since: now_ns() });
                self.core.connected();
            }
            Err(_) => self.wait_longer(),
        }
    }

    fn wait_longer(&mut self) {
        self.next_try = now_ns() + self.retry;
        self.retry = (self.retry * 2).min(RETRY.1);
    }

    fn close(&mut self) {
        let Some(s) = self.socket.take() else { return };
        self.core.disconnected();
        if now_ns() - s.since >= RETRY.1 {
            // That was a good one. Padlane was probably started again.
            (self.retry, self.next_try) = (RETRY.0, 0);
        } else {
            self.wait_longer();
        }
    }

    /// False if the connection broke.
    fn read(&mut self) -> bool {
        let Some(s) = &mut self.socket else { return true };
        let mut chunk = [0; 16 * 1024];
        // Not endless, so that the rest gets its turn even if Padlane never stops talking.
        for _ in 0..64 {
            let n = match s.stream.read(&mut chunk) {
                Ok(0) => return false,
                Ok(n) => n,
                Err(e) if e.kind() == ErrorKind::WouldBlock => return true,
                Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                Err(_) => return false,
            };
            s.lines.take(&chunk[..n], |line| match line {
                _ if self.core.out.is_stuck() => {} // `run` closes the connection
                Some(line) => self.core.line(now_ns(), line),
                None => self.core.line_too_long(),
            });
        }
        true
    }

    /// False if the connection broke.
    fn write(&mut self) -> bool {
        let Some(s) = &mut self.socket else { return true };
        while let Some(bytes) = self.core.out.next() {
            match s.stream.write(bytes) {
                Ok(n) => self.core.out.wrote(n),
                Err(e) if e.kind() == ErrorKind::WouldBlock => return true,
                Err(e) if e.kind() == ErrorKind::Interrupted => {}
                Err(_) => return false,
            }
        }
        true
    }
}
