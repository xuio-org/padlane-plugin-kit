//! The conversations of the contract with the demo plugin in the shell.
use super::{block_at, demo::Demo, start, TrackInfo};
use crate::vst::Shell;
use padlane_link::transcript::{is_for_plugin, play, FakeHost, Stage};
use padlane_link::Link;
use serde_json::Value as Json;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};
use vst3::Steinberg::Vst::ChannelContext::IInfoListenerTrait;
use vst3::Steinberg::Vst::*;

const FRAMES: usize = 512;
const RATE: f64 = 48000.0;

/// What the audio thread gets from its host.
struct Desk {
    /// Playing, tempo, beats, and since when.
    transport: Mutex<(bool, f64, f64, Instant)>,
    gone: AtomicBool,
}

/// An instance and the thread that plays it.
struct Player {
    shell: Arc<Shell<Demo>>,
    desk: Arc<Desk>,
    /// Parameter and value for the next block. The answer comes when the block is over.
    moves: mpsc::Sender<(u32, f64, mpsc::Sender<()>)>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Player {
    fn new(shell: Shell<Demo>) -> Self {
        start(&shell, RATE, FRAMES as i32, false);
        let shell = Arc::new(shell);
        let desk = Arc::new(Desk { transport: Mutex::new((false, 120.0, 0.0, Instant::now())), gone: AtomicBool::new(false) });
        let (moves, incoming) = mpsc::channel::<(u32, f64, mpsc::Sender<()>)>();
        let (s, d) = (shell.clone(), desk.clone());
        let thread = std::thread::spawn(move || {
            let time = Duration::from_secs_f64(FRAMES as f64 / RATE);
            let mut next = Instant::now();
            while !d.gone.load(SeqCst) {
                let now = incoming.try_recv().ok();
                if let Some((vst, v, _)) = &now {
                    let mut side = crate::core::lock(&s.instance.side);
                    let side = side.as_mut().unwrap();
                    side.block.param(&s.instance.core, *vst, [(0, *v)].into_iter());
                }
                block_at(&s, 0.0, FRAMES, Some(context(&d))); // silence, as 24-bins.jsonl expects
                if let Some((_, _, done)) = now {
                    let _ = done.send(());
                }
                next += time;
                std::thread::sleep(next.saturating_duration_since(Instant::now()));
            }
        });
        Player { shell, desk, moves, thread: Some(thread) }
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        self.desk.gone.store(true, SeqCst);
        let ended = self.thread.take().unwrap().join();
        unsafe { self.shell.setActive(0) };
        if !std::thread::panicking() {
            ended.unwrap();
        }
    }
}

fn context(desk: &Desk) -> ProcessContext {
    use ProcessContext_::StatesAndFlags_::*;
    let (playing, tempo, beats, since) = *desk.transport.lock().unwrap();
    let mut c: ProcessContext = unsafe { std::mem::zeroed() };
    c.state = (kTempoValid | kProjectTimeMusicValid | if playing { kPlaying } else { 0 }) as u32;
    c.tempo = tempo;
    c.projectTimeMusic = beats + if playing { since.elapsed().as_secs_f64() * tempo / 60.0 } else { 0.0 };
    c
}

struct Room {
    link: Link,
    here: HashMap<String, Player>,
}

impl Room {
    fn add(&mut self, who: &str, track: Option<&str>, before: impl FnOnce(&Shell<Demo>)) {
        let mut shell = Shell::<Demo>::new().unwrap();
        Arc::get_mut(&mut shell.instance.padlane).unwrap().link = Some(self.link.clone());
        if let Some(name) = track {
            let info = vst3::ComWrapper::new(TrackInfo { name: name.to_string(), index: 0, colour: Some(0xffff0000) });
            unsafe { shell.setChannelContextInfos(info.as_com_ref().unwrap().as_ptr()) };
        }
        before(&shell);
        self.here.insert(who.into(), Player::new(shell));
    }
}

impl Stage for Room {
    fn spawn(&mut self, who: &str, track: Option<&str>, label: Option<&str>) {
        self.add(who, track, |shell| shell.instance.core.store.set_extra("label", label.into()));
    }
    fn remove(&mut self, who: &str) {
        self.here.remove(who).unwrap();
    }
    fn duplicate(&mut self, of: &str, who: &str) {
        let saved = self.here[of].shell.instance.core.save();
        self.add(who, Some("Drums"), |shell| shell.instance.load(&saved).unwrap());
    }
    fn param(&mut self, who: &str, name: &str, v: &Json) {
        let player = &self.here[who];
        let core = &player.shell.instance.core;
        let id = core.store.id(name).unwrap();
        let v = match v.as_str() {
            Some(text) => core.store.from_text(id, text).unwrap(),
            None => v.as_f64().unwrap(),
        };
        // A trigger goes from 0 to 1 as it is.
        let v = if core.store.is_trigger(id) { v } else { core.store.to_normal(id, v) };
        let (done, wait) = mpsc::channel();
        player.moves.send((core.params[core.param_of(id).unwrap()].vst, v, done)).unwrap();
        wait.recv_timeout(Duration::from_secs(5)).unwrap();
    }
    fn offline(&mut self, who: &str, on: bool) {
        let mode = if on { ProcessModes_::kOffline } else { ProcessModes_::kRealtime };
        let mut setup = ProcessSetup { processMode: mode as i32, symbolicSampleSize: 0, maxSamplesPerBlock: FRAMES as i32, sampleRate: RATE };
        unsafe { self.here[who].shell.setupProcessing(&mut setup) };
    }
    fn transport(&mut self, who: &str, playing: bool, bpm: f64, beats: f64) {
        *self.here[who].desk.transport.lock().unwrap() = (playing, bpm, beats, Instant::now());
    }
    fn value(&mut self, who: &str, name: &str) -> Json {
        let store = &self.here[who].shell.instance.core.store;
        store.value(store.id(name).unwrap()).to_json()
    }
}

#[test]
fn all_transcripts_for_plugins() {
    let contract = concat!(env!("CARGO_MANIFEST_DIR"), "/../../contract");
    let manifest = std::fs::read_to_string(format!("{contract}/demo.manifest.json")).unwrap();
    let files = std::fs::read_dir(format!("{contract}/transcripts")).unwrap().map(|f| f.unwrap().path());
    let mine: Vec<_> = files.map(|f| (f.clone(), std::fs::read_to_string(f).unwrap())).filter(|(_, t)| is_for_plugin(t)).collect();
    assert_eq!(mine.len(), 20);
    let run = |text: &str| {
        let mut host = FakeHost::new().unwrap();
        let mut room = Room { link: Link::new(host.path()), here: HashMap::new() };
        play(&mut host, text, &manifest, &mut room)
    };
    let problems: Vec<String> = std::thread::scope(|s| {
        let all: Vec<_> = mine.iter().map(|(f, text)| (f, s.spawn(move || run(text)))).collect();
        all.into_iter().filter_map(|(f, t)| Some(format!("{}: {}", f.file_name()?.to_string_lossy(), t.join().unwrap().err()?))).collect()
    });
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}
