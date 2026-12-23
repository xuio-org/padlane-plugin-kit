//! What all parts of one instance share, without knowing the author's type: values, parameters, streams, events.
use crate::bins::BinsCell;
use crate::clock::{now_ns, Clock};
use crate::guard::panic_text;
use crate::ring::{ring, Receiver, Sender};
use crate::text::wstr;
use crate::track::Track;
use crate::transport::{Change, Transport};
use padlane_model::*;
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::*};
use std::sync::{Arc, Mutex, MutexGuard};

/// An event from the audio thread and an anchor carry at most this many fields.
pub const MAX_FIELDS: usize = 8;
/// Parameter points of one block. A host sends a handful; more than this only loses precision, never the last value.
const MAX_POINTS: usize = 4096;
const MAX_PRESSES: usize = 1024;
const MAX_NOTES: usize = 1024;
/// Values that change at a beat in one block. More only lose their exact sample.
const MAX_TURNS: usize = 256;
/// Events and messages that wait to be fetched.
const MAX_WAITING: usize = 256;

/// A poisoned lock is used as it is: nothing in here leaves data half changed.
pub(crate) fn lock<T: ?Sized>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// The id of the plugin class, made from the manifest's `kind`.
pub fn class_id(kind: &str) -> [u8; 16] {
    let h = kind.bytes().fold(0x6c62_272e_07bb_0142_62b8_2175_6295_c58du128, |h, b| {
        (h ^ b as u128).wrapping_mul(0x0000_0000_0100_0000_0000_0000_0000_013b)
    });
    h.to_be_bytes()
}

/// A parameter of the plugin in Live.
pub struct Param {
    pub id: Id,
    pub vst: u32,
    pub title: String,
    /// 0 = moves freely.
    pub steps: i32,
    pub default: f64,
    pub kind: ParamKind,
    /// What Live's knob showed last and `process` hasn't seen yet, as bits. [`NOTHING`] = nothing.
    shown: AtomicU64,
    /// Changes from outside that Live was told: value and time. Live sends each back.
    echoes: [AtomicU64; 8],
    next_echo: AtomicUsize,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ParamKind {
    /// Goes in a straight line from point to point.
    Smooth,
    /// Jumps.
    Step,
    Choice,
    Trigger,
    Hold,
}

const NOTHING: u64 = u64::MAX;
/// Live answers within a few blocks. Later the same value is a new movement.
const ECHO_MS: u32 = 500;

fn now_ms() -> u32 {
    (now_ns() / 1_000_000) as u32
}

impl Param {
    /// Live is about to be told `v` and will send it back.
    fn expect_echo(&self, v: f64) {
        let at = self.next_echo.fetch_add(1, AcqRel) % self.echoes.len();
        self.echoes[at].store((((v as f32).to_bits() as u64) << 32) | now_ms().max(1) as u64, Release);
    }

    /// Is this only Live's answer to a change from outside? Taking it as a change would jump back to an older value
    /// while somebody is dragging.
    fn is_echo(&self, v: f64) -> bool {
        let (first, now) = (self.next_echo.load(Acquire), now_ms());
        for i in 0..self.echoes.len() {
            let sent = self.echoes[(first + i) % self.echoes.len()].load(Acquire);
            let fresh = sent != 0 && now.wrapping_sub(sent as u32) < ECHO_MS;
            if fresh && (f32::from_bits((sent >> 32) as u32) - v as f32).abs() < 1e-6 {
                // This one and all before it are done.
                (0..=i).for_each(|k| self.echoes[(first + k) % self.echoes.len()].store(0, Release));
                return true;
            }
        }
        false
    }

    pub fn show(&self, v: f64) {
        self.shown.store(v.to_bits(), Release);
    }
    fn shown(&self) -> Option<f64> {
        Some(self.shown.load(Acquire)).filter(|b| *b != NOTHING).map(f64::from_bits)
    }
}

/// Something that moves by itself: at `at_ns` it was at `pos`, and it goes on by `per_sec` every second.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Moving {
    pub pos: f64,
    pub per_sec: f64,
    /// See [`Context::at_ns`](crate::Context::at_ns).
    pub at_ns: u64,
    pub running: bool,
    /// The position starts again at 0 here. 0 = never.
    pub length: f64,
    /// In the order of the manifest: a bool as 0 or 1, a choice as its index.
    pub fields: [f64; MAX_FIELDS],
    /// A change that is already certain.
    pub next: Option<Next>,
}

/// From `at_ns` on the position is `pos` and the fields are these.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Next {
    pub at_ns: u64,
    pub pos: f64,
    pub fields: [f64; MAX_FIELDS],
}

const WORDS: usize = 8 + 2 * MAX_FIELDS;

/// The newest state of a stream. Written on the audio thread, read by whoever sends it.
pub struct StreamCell {
    /// Odd while somebody writes. 0 = nothing was written yet.
    turn: AtomicU64,
    words: [AtomicU64; WORDS],
}

impl StreamCell {
    fn new() -> Self {
        StreamCell { turn: AtomicU64::new(0), words: std::array::from_fn(|_| AtomicU64::new(0)) }
    }

    fn write(&self, words: &[u64]) {
        let turn = self.turn.load(Relaxed);
        // Two writers at once would mix their values. The second one gives up; the next block writes again.
        if turn % 2 == 1 || self.turn.compare_exchange(turn, turn + 1, AcqRel, Relaxed).is_err() {
            return;
        }
        for (cell, w) in self.words.iter().zip(words) {
            cell.store(*w, Release);
        }
        self.turn.store(turn + 2, Release);
    }

    fn read(&self) -> Option<[u64; WORDS]> {
        // A write takes nanoseconds, so a few attempts are plenty.
        for _ in 0..1000 {
            let turn = self.turn.load(Acquire);
            if turn == 0 {
                return None;
            }
            let words = std::array::from_fn(|i| self.words[i].load(Acquire));
            if turn.is_multiple_of(2) && self.turn.load(Acquire) == turn {
                return Some(words);
            }
            std::hint::spin_loop();
        }
        None
    }

    pub fn level(&self, v: f64) {
        self.write(&[v.to_bits()]);
    }

    pub fn anchor(&self, m: &Moving) {
        let next = m.next.unwrap_or_default();
        let mut w = [0; WORDS];
        w[..8].copy_from_slice(&[
            m.pos.to_bits(),
            m.per_sec.to_bits(),
            m.at_ns,
            m.running as u64,
            m.length.to_bits(),
            m.next.is_some() as u64,
            next.at_ns,
            next.pos.to_bits(),
        ]);
        for i in 0..MAX_FIELDS {
            w[8 + i] = m.fields[i].to_bits();
            w[8 + MAX_FIELDS + i] = next.fields[i].to_bits();
        }
        self.write(&w);
    }

    pub fn read_level(&self) -> Option<f64> {
        self.read().map(|w| f64::from_bits(w[0]))
    }

    pub fn read_anchor(&self) -> Option<Moving> {
        let w = self.read()?;
        let f = |i: usize| f64::from_bits(w[i]);
        Some(Moving {
            pos: f(0),
            per_sec: f(1),
            at_ns: w[2],
            running: w[3] != 0,
            length: f(4),
            next: (w[5] != 0).then(|| Next { at_ns: w[6], pos: f(7), fields: std::array::from_fn(|i| f(8 + MAX_FIELDS + i)) }),
            fields: std::array::from_fn(|i| f(8 + i)),
        })
    }
}

/// An event on its way from the audio thread.
#[derive(Clone, Copy)]
pub struct RawEvent {
    pub event: usize,
    pub len: usize,
    pub fields: [f64; MAX_FIELDS],
}

/// What a block sends out.
pub struct Outbox {
    events: Sender<RawEvent>,
    /// Parameter, sample, value 0..1.
    pub params: Vec<(usize, usize, f64)>,
}

impl Outbox {
    pub fn new() -> (Self, Receiver<RawEvent>) {
        let (events, receiver) = ring(MAX_WAITING);
        (Outbox { events, params: Vec::with_capacity(MAX_PRESSES) }, receiver)
    }
    pub fn event(&mut self, core: &Core, e: RawEvent) {
        if self.events.push(e).is_err() {
            core.dropped_events.fetch_add(1, Relaxed);
        }
    }
    pub fn param(&mut self, param: usize, sample: usize, v: f64) {
        // Only the last value of a sample counts.
        if let Some(last) = self.params.iter_mut().find(|p| p.0 == param && p.1 == sample) {
            last.2 = v;
        } else if self.params.len() < self.params.capacity() {
            self.params.push((param, sample, v));
        }
    }
}

pub struct PressAt {
    pub id: Id,
    pub sample: usize,
    pub on: bool,
}

/// Where a parameter's points of this block are.
#[derive(Clone, Copy, Default)]
struct Moves {
    from: usize,
    to: usize,
    /// The value 0..1 before the first point.
    start: f64,
}

/// Something that waits for a position of the song.
struct Waiting {
    what: Timed,
    beat: f64,
    /// Where it acts in this piece, if it does.
    sample: Option<usize>,
}

/// A value that changed at a beat.
struct Turn {
    id: Id,
    sample: usize,
    before: f64,
    after: f64,
}

/// Everything that arrives with a block of the host.
pub struct Block {
    /// In the order sent. Never more than [`MAX_TIMED`].
    waiting: Vec<Waiting>,
    turns: Vec<Turn>,
    /// What Live's hold parameters do in this block: sample, hold, on. Sorted by sample.
    live_holds: Vec<(usize, usize, bool)>,
    points: Vec<(usize, f64)>,
    moves: Vec<Moves>,
    /// Was the last value of a trigger or hold parameter on?
    was_on: Vec<bool>,
    /// The holds as `process` knows them.
    held: Vec<bool>,
    /// Sorted by sample.
    pub presses: Vec<PressAt>,
    pub notes: Vec<crate::Note>,
    pub clock: Clock,
}

impl Block {
    pub fn new(core: &Core) -> Self {
        Block {
            waiting: Vec::with_capacity(MAX_TIMED),
            turns: Vec::with_capacity(MAX_TURNS),
            live_holds: Vec::with_capacity(MAX_PRESSES),
            points: Vec::with_capacity(MAX_POINTS),
            moves: vec![Moves::default(); core.params.len()],
            was_on: vec![false; core.params.len()],
            held: vec![false; core.holds.len()],
            presses: Vec::with_capacity(MAX_PRESSES),
            notes: Vec::with_capacity(MAX_NOTES),
            clock: Clock::default(),
        }
    }

    /// Before the parameters of a new block come in. Presses and notes stay until a block with sound has shown them.
    /// A call without samples leaves what comes from outside Live in the store, where it can still be forgotten.
    pub fn begin(&mut self, core: &Core, frames: usize) {
        self.points.clear();
        self.moves.fill(Moves::default());
        if frames > 0 {
            self.take_presses(core);
        }
        if core.any_shown.swap(false, AcqRel) {
            core.params.iter().for_each(|p| p.shown.store(NOTHING, Release));
        }
    }

    fn take_presses(&mut self, core: &Core) {
        for id in &core.triggers {
            for _ in 0..core.store.take_triggers(*id).min(16) {
                self.press(*id, 0, true);
            }
        }
        for (i, id) in core.holds.iter().enumerate() {
            let (tapped, on) = (core.store.take_presses(*id) > 0, core.store.is_on(*id));
            // Both edges or none.
            if tapped && !on && !self.held[i] && self.presses.len() + 2 <= self.presses.capacity() {
                self.press(*id, 0, true);
                self.press(*id, 0, false);
            }
            self.hold_is(core, i, 0);
        }
    }

    /// False if there was no room.
    fn press(&mut self, id: Id, sample: usize, on: bool) -> bool {
        let room = self.presses.len() < self.presses.capacity();
        if room {
            let after = self.presses.partition_point(|p| p.sample <= sample);
            self.presses.insert(after, PressAt { id, sample, on });
        }
        room
    }

    fn hold_is(&mut self, core: &Core, hold: usize, sample: usize) {
        let on = core.store.is_on(core.holds[hold]);
        // An edge without room is tried again with the next block.
        if self.held[hold] != on && self.press(core.holds[hold], sample, on) {
            self.held[hold] = on;
        }
    }

    /// The points of one parameter in this block, in order.
    pub fn param(&mut self, core: &Core, vst: u32, points: impl Iterator<Item = (usize, f64)>) {
        let Some(index) = core.param_by_vst(vst) else { return };
        let p = &core.params[index];
        match p.kind {
            ParamKind::Trigger => {
                for (sample, v) in points {
                    let on = v >= 0.5;
                    if on && !self.was_on[index] {
                        self.press(p.id, sample, true);
                    }
                    self.was_on[index] = on;
                }
            }
            ParamKind::Hold => {
                let hold = core.holds.iter().position(|h| *h == p.id);
                for (sample, v) in points {
                    let Some(hold) = hold else { return };
                    if self.live_holds.len() == self.live_holds.capacity() {
                        // The oldest act now: that is less exact, but nothing is lost and nothing stays on.
                        self.live_holds(core, self.live_holds[0].0);
                    }
                    let after = self.live_holds.partition_point(|h| h.0 <= sample);
                    self.live_holds.insert(after, (sample, hold, v >= 0.5));
                }
            }
            _ => {
                let from = self.points.len();
                let mut last = None;
                for (sample, v) in points {
                    if p.is_echo(v) {
                        continue;
                    }
                    last = Some(v);
                    if self.points.len() < self.points.capacity() {
                        self.points.push((sample, v));
                    }
                }
                let Some(last) = last else { return };
                self.moves[index] = Moves { from, to: self.points.len(), start: core.store.to_normal(p.id, core.store.get(p.id)) };
                core.store.set_from_live(p.id, core.store.from_normal(p.id, last));
            }
        }
    }

    /// What Live's hold parameters do up to this sample.
    pub fn live_holds(&mut self, core: &Core, up_to: usize) {
        let n = self.live_holds.partition_point(|h| h.0 <= up_to);
        for i in 0..n {
            let (sample, hold, on) = self.live_holds[i];
            core.store.hold_live(core.holds[hold], on);
            self.hold_is(core, hold, sample);
        }
        self.live_holds.drain(..n);
    }

    /// A piece of the block begins at `from`: whatever waits for a position in it acts, each on its sample, in one
    /// row with Live's holds.
    pub fn piece(&mut self, core: &Core, t: &Transport, from: usize, len: usize, offline: bool, out: &mut Outbox) {
        let store = &core.store;
        for w in &mut self.waiting {
            w.beat = t.after_jump(w.beat, false);
            // Further away than before means now: a hold could stay on for minutes.
            w.sample = if t.started_over() { Some(0) } else { t.sample_of(w.beat) };
        }
        while self.waiting.len() < MAX_TIMED {
            let Some(what) = store.take_timed() else { break };
            let beat = t.place(what.beat);
            // Sent just before a jump back: now too. After a start it was sent for what plays now, so it waits.
            let back = t.change == Change::Seek && t.started_over();
            self.waiting.push(Waiting { what, beat, sample: if back { Some(0) } else { t.sample_of(beat) } });
        }
        // Nobody plays while Live exports. What was let go of is void too.
        self.waiting.retain(|w| {
            let stays = !offline && !store.is_void(&w.what);
            if !stays {
                store.forget(&w.what);
            }
            stays
        });
        // The first of the smallest, so those on the same sample keep their order.
        while let Some(i) = (0..self.waiting.len()).filter(|i| self.waiting[*i].sample.is_some()).min_by_key(|i| self.waiting[*i].sample) {
            let w = self.waiting.remove(i);
            let sample = from + w.sample.unwrap_or(0);
            self.live_holds(core, sample);
            self.act(core, &w.what, sample, out);
        }
        self.live_holds(core, from + len - 1);
        self.waiting.iter_mut().for_each(|w| w.beat = t.after_jump(w.beat, true));
    }

    fn act(&mut self, core: &Core, what: &Timed, sample: usize, out: &mut Outbox) {
        let (id, before) = (what.id, core.store.get(what.id));
        if !core.store.act(what) {
            return;
        }
        if core.store.is_trigger(id) {
            self.press(id, sample, true);
        } else if let Some(hold) = core.holds.iter().position(|h| *h == id) {
            self.hold_is(core, hold, sample);
        } else {
            let after = core.store.get(id);
            if self.turns.len() < self.turns.capacity() {
                self.turns.push(Turn { id, sample, before, after });
            }
            if let Some(param) = core.param_of(id) {
                out.param(param, sample, core.store.to_normal(id, after));
            }
        }
    }

    pub fn note(&mut self, note: crate::Note) {
        if self.notes.len() < self.notes.capacity() {
            self.notes.push(note);
        }
    }

    /// The value at a sample.
    pub fn at(&self, core: &Core, id: Id, param: Option<usize>, sample: usize) -> f64 {
        // What was sent for a beat counts from its sample on, also against Live's automation.
        let mut before = None;
        for turn in self.turns.iter().rev().filter(|t| t.id == id) {
            if turn.sample <= sample {
                return turn.after;
            }
            before = Some(turn.before);
        }
        let moves = param.map(|p| (self.moves[p], core.params[p].kind));
        let Some((m, kind)) = moves.filter(|(m, _)| m.to > m.from) else { return before.unwrap_or_else(|| core.store.get(id)) };
        let points = &self.points[m.from..m.to];
        let after = points.partition_point(|p| p.0 <= sample);
        // The value before the block belongs to the sample before it.
        let (x0, v0) = if after == 0 { (-1.0, m.start) } else { (points[after - 1].0 as f64, points[after - 1].1) };
        let v = match points.get(after) {
            Some((x1, v1)) if kind == ParamKind::Smooth => v0 + (v1 - v0) * (sample as f64 - x0) / (*x1 as f64 - x0),
            _ => v0,
        };
        core.store.from_normal(id, v)
    }

    /// `process` has seen this block.
    pub fn done(&mut self) {
        self.presses.clear();
        self.notes.clear();
        self.turns.clear();
    }
}

/// An event for whoever listens.
#[derive(Clone, Debug, PartialEq)]
pub struct SentEvent {
    pub name: String,
    pub data: Value,
}

/// A message for the person who writes the plugin.
#[derive(Clone, Debug, PartialEq)]
pub struct LogLine {
    pub error: bool,
    pub msg: String,
}

type Follower = (Id, Box<dyn Fn(&Value) -> bool + Send>);

/// What changed and hasn't been passed on yet.
#[derive(Default)]
struct News {
    dirty: Mutex<BTreeSet<Id>>,
    followers: Mutex<Vec<Follower>>,
    /// Something in the saved state changed that Live doesn't see: it has to hear that there is something to save.
    unsaved: AtomicBool,
}

/// One instance of a plugin.
pub struct Core {
    pub store: Arc<Store>,
    pub params: Vec<Param>,
    pub triggers: Vec<Id>,
    pub holds: Vec<Id>,
    pub streams: Vec<StreamCell>,
    /// In the same order as `streams`; only for those of the type `bins`.
    pub bins: Vec<Option<BinsCell>>,
    pub offline: AtomicBool,
    /// Counts what the audio thread couldn't send.
    pub dropped_events: AtomicU64,
    any_shown: AtomicBool,
    /// Vst id and place in `params`, sorted.
    by_vst: Vec<(u32, usize)>,
    by_id: BTreeMap<Id, usize>,
    types: BTreeMap<Id, Type>,
    news: Arc<News>,
    /// As it was at the last look.
    label: Mutex<Option<serde_json::Value>>,
    events: Mutex<VecDeque<SentEvent>>,
    log: Mutex<VecDeque<LogLine>>,
    track: Mutex<Track>,
    /// It was active once: from then on Padlane may know it by its id.
    pub was_active: AtomicBool,
}

impl Core {
    /// The error names everything that is wrong with the manifest.
    pub fn new(manifest: Manifest) -> Result<Arc<Self>, String> {
        let store = Store::new(manifest).map_err(|why| why.join("\n"))?;
        let m = store.manifest();
        let id = |name: &str| store.id(name).expect("the store knows every name of its manifest");
        let (mut params, mut types) = (Vec::new(), BTreeMap::new());
        let mut add = |name: &str, label: &Option<String>, kind, steps, default| {
            let title = label.clone().unwrap_or_else(|| title(name));
            let empty = std::array::from_fn(|_| AtomicU64::new(0));
            let (shown, next_echo) = (AtomicU64::new(NOTHING), AtomicUsize::new(0));
            params.push(Param { id: id(name), vst: param_id(name), title, steps, default, kind, shown, echoes: empty, next_echo });
        };
        for (name, v) in &m.values {
            types.insert(id(name), v.ty.clone());
            if v.automate {
                let whole = |r: &Range| (r.max.unwrap_or(0.0) - r.min.unwrap_or(0.0)) as i32;
                let (kind, steps) = match &v.ty {
                    Type::Bool => (ParamKind::Step, 1),
                    Type::Int(r) => (ParamKind::Step, whole(r)),
                    Type::Choice { options } => (ParamKind::Choice, options.len() as i32 - 1),
                    _ => (ParamKind::Smooth, 0),
                };
                add(name, &v.label, kind, steps, store.to_normal(id(name), store.get(id(name))));
            }
        }
        for (name, p) in m.triggers.iter().filter(|(_, p)| p.automate) {
            add(name, &p.label, ParamKind::Trigger, 1, 0.0);
        }
        for (name, p) in m.holds.iter().filter(|(_, p)| p.automate) {
            add(name, &p.label, ParamKind::Hold, 1, 0.0);
        }
        let mut by_vst: Vec<_> = params.iter().enumerate().map(|(i, p)| (p.vst, i)).collect();
        by_vst.sort_unstable();

        let news = Arc::new(News::default());
        // The values that are saved and no parameters: Live doesn't see them change.
        let unseen: BTreeSet<Id> = m.values.iter().filter(|(_, v)| v.save && !v.automate).map(|(n, _)| id(n)).collect();
        let (told, weak) = (news.clone(), Arc::downgrade(&store));
        store.on_change(move |id, origin| {
            if origin != Origin::Load && unseen.contains(&id) {
                told.unsaved.store(true, Release);
            }
            if origin != Origin::Plugin {
                lock(&told.dirty).insert(id);
            }
            let mut followers = lock(&told.followers);
            if let (true, Some(store)) = (followers.iter().any(|f| f.0 == id), weak.upgrade()) {
                let v = store.value(id);
                // A panic in the author's conversion must not reach whoever changed the value.
                followers.retain(|f| f.0 != id || catch_unwind(AssertUnwindSafe(|| f.1(&v))).unwrap_or(true));
            }
        });
        Ok(Arc::new(Core {
            by_id: params.iter().enumerate().map(|(i, p)| (p.id, i)).collect(),
            params,
            triggers: m.triggers.iter().map(|(n, _)| id(n)).collect(),
            holds: m.holds.iter().map(|(n, _)| id(n)).collect(),
            streams: m.streams.iter().map(|_| StreamCell::new()).collect(),
            bins: m.streams.iter().map(|(_, s)| match s.kind {
                StreamKind::Bins { len, min, max, .. } => Some(BinsCell::new(len, min, max)),
                _ => None,
            }).collect(),
            offline: AtomicBool::new(false),
            dropped_events: AtomicU64::new(0),
            any_shown: AtomicBool::new(false),
            by_vst,
            types,
            news,
            label: Mutex::default(),
            events: Mutex::default(),
            log: Mutex::default(),
            track: Mutex::default(),
            was_active: AtomicBool::new(false),
            store: store.clone(),
        }))
    }

    pub fn value_type(&self, id: Id) -> Option<&Type> {
        self.types.get(&id)
    }
    pub fn param_of(&self, id: Id) -> Option<usize> {
        self.by_id.get(&id).copied()
    }
    pub fn param_by_vst(&self, vst: u32) -> Option<usize> {
        self.by_vst.binary_search_by_key(&vst, |p| p.0).ok().map(|i| self.by_vst[i].1)
    }

    /// Live's knob moved. While the sound runs the same value comes with the next block, so it is only shown.
    pub fn knob(&self, param: usize, v: f64, running: bool) {
        let p = &self.params[param];
        if running {
            p.show(v);
            self.any_shown.store(true, Release);
        } else if p.kind != ParamKind::Trigger {
            self.store.set_from_live(p.id, self.store.from_normal(p.id, v));
        }
    }

    /// What Live's knob shows, 0..1.
    pub fn knob_value(&self, param: usize) -> f64 {
        let p = &self.params[param];
        p.shown().unwrap_or_else(|| self.store.to_normal(p.id, self.store.get(p.id)))
    }

    /// Does Live have to hear that there is something to save? True once after every change.
    pub fn take_unsaved(&self) -> bool {
        self.news.unsaved.swap(false, AcqRel)
    }

    /// The connection writes the label straight into the store, so the control thread looks at it.
    pub fn look_at_label(&self) {
        let mut last = lock(&self.label);
        let now = self.store.extra("label").filter(|l| !l.is_null());
        if *last != now {
            *last = now;
            self.news.unsaved.store(true, Release);
        }
    }

    pub fn put(&self, id: Id, v: Value) {
        if let Err(e) = self.store.put(id, v) {
            self.log(true, format!("{}: {e}", self.store.name(id)));
        }
    }

    pub fn follow<T>(&self, id: Id, make: impl FnOnce(&Value) -> (T, Box<dyn Fn(&Value) -> bool + Send>)) -> T {
        // A change in between waits for this lock and then hands over the newer value.
        let mut followers = lock(&self.news.followers);
        let (reader, follower) = make(&self.store.value(id));
        followers.push((id, follower));
        reader
    }

    /// The names that changed since the last call, for `Control::changed`.
    pub fn take_changed(&self) -> BTreeSet<Id> {
        std::mem::take(&mut lock(&self.news.dirty))
    }

    /// Fields by their place in the manifest become an object.
    pub fn named_fields(&self, fields: &[(String, Field)], v: &[f64]) -> Value {
        Value::object(fields.iter().zip(v).map(|((name, f), v)| {
            let v = match &f.ty {
                Type::Bool => Value::Bool(*v != 0.0),
                Type::Int(_) => Value::Int(v.round() as i64),
                Type::Choice { options } => options.get(*v as usize).map_or(Value::Null, |o| Value::Text(o.clone())),
                _ => Value::Number(*v),
            };
            (name.clone(), v)
        }))
    }

    pub fn raw_event(&self, e: RawEvent) {
        let fields = &self.store.manifest().events[e.event].1.fields;
        self.send_event(e.event, self.named_fields(fields, &e.fields[..e.len]));
    }

    pub fn send_event(&self, event: usize, data: Value) {
        let mut events = lock(&self.events);
        if events.len() == MAX_WAITING {
            events.pop_front();
            self.dropped_events.fetch_add(1, Relaxed);
        }
        events.push_back(SentEvent { name: self.store.manifest().events[event].0.clone(), data });
    }

    pub fn take_events(&self) -> Vec<SentEvent> {
        lock(&self.events).drain(..).collect()
    }

    /// Goes to the system log and to whoever listens.
    pub fn log(&self, error: bool, msg: String) {
        eprintln!("{}: {msg}", self.store.manifest().kind);
        let mut log = lock(&self.log);
        if log.len() == MAX_WAITING {
            log.pop_front();
        }
        log.push_back(LogLine { error, msg });
    }

    pub fn take_log(&self) -> Vec<LogLine> {
        lock(&self.log).drain(..).collect()
    }

    pub fn track(&self) -> Track {
        lock(&self.track).clone()
    }
    pub fn edit_track(&self, edit: impl FnOnce(&mut Track)) {
        edit(&mut lock(&self.track));
    }

    pub fn save(&self) -> String {
        self.store.save()
    }

    pub fn load(&self, saved: &str) -> Result<(), PluginError> {
        // Once it was active it keeps its id, even if the state came from another instance.
        let id = self.store.extra("instance").filter(|_| self.was_active.load(Acquire));
        // A loaded label is no edit.
        let mut label = lock(&self.label);
        self.store.load(saved)?;
        *label = self.store.extra("label").filter(|l| !l.is_null());
        drop(label);
        if let Some(id) = id {
            self.store.set_extra("instance", id);
        }
        Ok(())
    }

    /// Runs the author's code beside the sound. A panic becomes an error and is logged.
    pub fn careful<R>(&self, what: &str, f: impl FnOnce() -> R) -> Result<R, PluginError> {
        catch_unwind(AssertUnwindSafe(f)).map_err(|p| {
            let msg = format!("{what} panicked: {}", panic_text(&*p));
            self.log(true, msg.clone());
            PluginError::new(Code::Panic, msg)
        })
    }

    /// Notes that Live is about to be told this value (0..1).
    pub fn telling_live(&self, param: usize, v: f64) {
        self.params[param].expect_echo(v);
    }

    /// Text of a parameter at a place of its knob.
    pub fn param_text(&self, param: usize, v: f64) -> String {
        let p = &self.params[param];
        match p.kind {
            ParamKind::Trigger | ParamKind::Hold => if v >= 0.5 { "On" } else { "Off" }.into(),
            _ => self.store.to_text(p.id, self.store.from_normal(p.id, v)),
        }
    }

    /// The place of the knob for a text that somebody typed.
    pub fn param_from_text(&self, param: usize, text: &[u16]) -> Option<f64> {
        let (p, text) = (&self.params[param], wstr(text));
        match p.kind {
            ParamKind::Trigger | ParamKind::Hold => match text.trim().to_lowercase().as_str() {
                "on" | "1" => Some(1.0),
                "off" | "0" => Some(0.0),
                _ => None,
            },
            _ => self.store.from_text(p.id, text.trim()).map(|v| self.store.to_normal(p.id, v)),
        }
    }
}

/// "filterCutoff" and "filter_cutoff" are shown as "Filter Cutoff".
fn title(name: &str) -> String {
    let mut out = String::new();
    let mut start = true;
    for c in name.chars() {
        if c == '_' || c == '-' || c == '.' {
            start = true;
            continue;
        }
        if (start || c.is_uppercase()) && !out.is_empty() {
            out.push(' ');
        }
        out.extend(c.to_uppercase().filter(|_| start).chain(Some(c).filter(|_| !start)));
        start = false;
    }
    out
}

/// The audio thread borrows it for the length of a block.
pub type OutCell = RefCell<Outbox>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_and_titles_come_from_names() {
        assert_eq!(class_id("a"), 0xd228_cb69_6f1a_8caf_7891_2b70_4e4a_8964u128.to_be_bytes()); // a published FNV-1a value
        assert_eq!(title("filterCutoff"), "Filter Cutoff");
        assert_eq!(title("mix_2"), "Mix 2");
    }

    #[test]
    fn letting_go_is_not_lost_when_the_block_is_full() {
        use crate::model::{Class, Press};
        let manifest = Manifest::new("org.example.full", "Full", "0.1.0", Class::Effect);
        let core = Core::new(manifest.trigger("kick", Press::new().automate()).hold("grip", Press::new().automate())).unwrap();
        let mut block = Block::new(&core);
        block.begin(&core, 64);
        // One press more, so that the edge without room is one that lets go.
        block.param(&core, param_id("kick"), [(0, 1.0)].into_iter());
        block.param(&core, param_id("grip"), (0..block.presses.capacity()).map(|i| (i, (i % 2 == 0) as u8 as f64)));
        block.live_holds(&core, usize::MAX);
        assert!(block.presses.last().unwrap().on);
        block.done();
        block.begin(&core, 64);
        block.live_holds(&core, usize::MAX);
        assert_eq!(block.presses.iter().map(|p| (p.sample, p.on)).collect::<Vec<_>>(), [(0, false)]);
    }

    #[test]
    fn a_stream_is_never_half_written() {
        let cell = StreamCell::new();
        assert_eq!(cell.read_anchor(), None);
        let m = |i: u64| Moving { pos: i as f64, at_ns: i, fields: [i as f64; 8], next: Some(Next { at_ns: i, pos: i as f64, fields: [i as f64; 8] }), ..Default::default() };
        std::thread::scope(|s| {
            s.spawn(|| (1..200_000).for_each(|i| cell.anchor(&m(i))));
            for _ in 0..50_000 {
                if let Some(got) = cell.read_anchor() {
                    assert_eq!(got, m(got.at_ns));
                }
            }
        });
        assert_eq!(cell.read_anchor(), Some(m(199_999)));
    }
}
