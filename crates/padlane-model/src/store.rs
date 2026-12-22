use crate::timed::{Queue, Timed, What, MAX_TIMED};
use crate::value::json_number;
use crate::{Code, Fit, Manifest, PluginError, Type, Value, MAX_VALUE_BYTES};
use serde_json::{Map, Value as Json};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicU8, Ordering::*};
use std::sync::{Arc, Mutex, MutexGuard, RwLock, TryLockError};

/// A value, trigger or hold of one [`Store`]. Look it up once by name, then use it everywhere.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Id(pub(crate) u32);

/// Who changed something.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Origin {
    /// Somebody in Padlane.
    Host,
    /// A parameter moved in Live.
    Live,
    /// A saved state was loaded.
    Load,
    /// The plugin itself.
    Plugin,
}

const ORIGINS: [Origin; 4] = [Origin::Host, Origin::Live, Origin::Load, Origin::Plugin];

/// Groups the changes of one movement, so that Live records it as one.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Gesture {
    /// The change is a complete movement.
    #[default]
    Whole,
    Begin,
    Change,
    End,
}

/// What Live has to be told about a parameter that was changed outside of it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LiveEdit {
    pub id: Id,
    pub edit: Edit,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Edit {
    Begin,
    /// The real value: a choice as its index, a bool as 0 or 1.
    Change(f64),
    End,
}

/// The whole state, or what a `set` really took.
#[derive(Clone, Debug, PartialEq)]
pub struct State {
    pub rev: u64,
    pub values: BTreeMap<String, Value>,
    /// Display text of every `int` and `number` in `values`.
    pub text: BTreeMap<String, String>,
}

/// Everything that changed between two revs, with the newest values.
#[derive(Clone, Debug, PartialEq)]
pub struct Delta {
    pub base: u64,
    pub rev: u64,
    pub set: BTreeMap<String, Value>,
    pub text: BTreeMap<String, String>,
}

/// What one reader has already seen. [`Store::snapshot`] and [`Store::changes_since`] move it on.
#[derive(Clone, Debug, Default)]
pub struct Cursor {
    rev: u64,
    seen: Vec<u64>,
}

enum Kind {
    /// bool, int, number, choice: lives in `bits`.
    Plain,
    /// text, colour, list, object, wave: lives in `Control::big`.
    Big,
    Trigger,
    Hold,
}

struct Slot {
    name: String,
    kind: Kind,
    ty: Type,
    read_only: bool,
    automate: bool,
    save: bool,
    first: Value,
    /// The number, as the bits of an f64.
    bits: AtomicU64,
    /// Trigger: presses nobody took yet. Hold: how many hold it from outside Live, plus LIVE.
    count: AtomicU32,
    /// Hold: presses from outside Live the audio thread hasn't looked at yet.
    presses: AtomicU32,
    /// Counts the changes of this slot. Written after the value and before `rev`.
    seq: AtomicU64,
    /// Origins the listeners don't know yet, one bit each.
    news: AtomicU8,
}

/// The bit in a hold's `count` that says: the parameter in Live holds it.
const LIVE: u32 = 1 << 31;

/// What only the control side touches.
struct Control {
    /// By slot; `None` for everything that isn't `Kind::Big`.
    big: Vec<Option<Arc<Value>>>,
    holders: BTreeSet<(Id, String)>,
    /// The holders that have something waiting for a beat, by their place in `Store::timed`. They aren't in `holders`.
    fingers: Vec<Option<(Id, String)>>,
    gestures: BTreeSet<Id>,
    edits: Vec<LiveEdit>,
    /// Fields of the saved state that aren't values: the shell's own and those of a newer version.
    extra: Map<String, Json>,
    /// Saved values this version doesn't know.
    strangers: Map<String, Json>,
    /// Saved values this version had to change, with the `seq` after loading. Until somebody changes
    /// such a value, saving writes the original again.
    originals: HashMap<usize, (Json, u64)>,
}

impl Slot {
    fn nearest(&self, v: f64) -> f64 {
        match &self.ty {
            Type::Number(r) => r.nearest(v),
            Type::Int(r) => r.nearest(v.round()),
            Type::Choice { options } => v.round().clamp(0.0, (options.len() - 1) as f64),
            _ => f64::from(v >= 0.5),
        }
    }

    /// Smallest, largest, logarithmic?
    fn span(&self) -> (f64, f64, bool) {
        match &self.ty {
            Type::Number(r) | Type::Int(r) => (r.min.unwrap_or(0.0), r.max.unwrap_or(0.0), r.log),
            Type::Choice { options } => (0.0, (options.len() - 1) as f64, false),
            _ => (0.0, 1.0, false),
        }
    }
}

type Listener = Arc<dyn Fn(Id, Origin) + Send + Sync>;
type Wake = Arc<dyn Fn() + Send + Sync>;
type Format = Arc<dyn Fn(f64) -> String + Send + Sync>;

/// The one owner of a plugin's state.
///
/// **Audio thread:** [`get`](Self::get), [`set`](Self::set), [`set_from_live`](Self::set_from_live),
/// [`hold_live`](Self::hold_live), [`trigger`](Self::trigger), [`take_triggers`](Self::take_triggers),
/// [`take_presses`](Self::take_presses), [`take_timed`](Self::take_timed), [`act`](Self::act), [`to_normal`](Self::to_normal), [`from_normal`](Self::from_normal) and
/// [`rev`](Self::rev) never lock, wait or allocate. Everything else is for the control side.
///
/// ```
/// use padlane_model::*;
/// let store = Store::new(Manifest::new("org.example.gain", "Gain", "0.1.0", Class::Effect)
///     .value("gain", Type::number(0.0, 1.0).unit("%").value().default(0.5)))?;
/// let gain = store.id("gain").unwrap();
/// store.set(gain, 0.7);
/// assert_eq!(store.get(gain), 0.7);
/// assert_eq!(store.state().text["gain"], "70 %");
/// # Ok::<(), Vec<String>>(())
/// ```
pub struct Store {
    manifest: Manifest,
    slots: Vec<Slot>,
    ids: HashMap<String, Id>,
    rev: AtomicU64,
    /// Some slot has `news`.
    news: AtomicBool,
    /// Held during a whole change on the control side, so that changes follow one another. Reading needs only `control`.
    writer: Mutex<()>,
    control: Mutex<Control>,
    timed: Queue,
    listeners: RwLock<Vec<Listener>>,
    wake: RwLock<Option<Wake>>,
    formats: RwLock<HashMap<Id, Format>>,
    /// Held while the listeners run, so that they run one after the other.
    telling: Mutex<()>,
}

/// A panic in the author's code must not make the state unusable, so a poisoned lock is used as it is:
/// nothing here leaves data half changed.
fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl Store {
    /// A new state with the defaults of the manifest. Refuses a manifest that breaks a rule, with every problem.
    pub fn new(manifest: Manifest) -> Result<Arc<Self>, Vec<String>> {
        manifest.validate()?;
        let slot = |name: &str, kind: Kind, automate: bool| Slot {
            name: name.into(),
            kind,
            ty: Type::Bool,
            read_only: true,
            automate,
            save: false,
            first: Value::Bool(false),
            bits: AtomicU64::new(0),
            count: AtomicU32::new(0),
            presses: AtomicU32::new(0),
            seq: AtomicU64::new(0),
            news: AtomicU8::new(0),
        };
        let mut slots = Vec::new();
        for (name, def) in &manifest.values {
            let plain = matches!(def.ty, Type::Bool | Type::Int(_) | Type::Number(_) | Type::Choice { .. });
            let first = def.first_value();
            slots.push(Slot {
                ty: def.ty.clone(),
                read_only: def.read_only || matches!(def.ty, Type::Wave { .. }),
                save: def.save,
                bits: AtomicU64::new(to_number(&def.ty, &first).to_bits()),
                first,
                ..slot(name, if plain { Kind::Plain } else { Kind::Big }, def.automate)
            });
        }
        slots.extend(manifest.triggers.iter().map(|(n, p)| slot(n, Kind::Trigger, p.automate)));
        slots.extend(manifest.holds.iter().map(|(n, p)| slot(n, Kind::Hold, p.automate)));
        let control = Control {
            big: slots.iter().map(|s| matches!(s.kind, Kind::Big).then(|| Arc::new(s.first.clone()))).collect(),
            holders: BTreeSet::new(),
            fingers: vec![None; MAX_TIMED],
            gestures: BTreeSet::new(),
            edits: Vec::new(),
            extra: Map::new(),
            strangers: Map::new(),
            originals: HashMap::new(),
        };
        Ok(Arc::new(Store {
            ids: slots.iter().enumerate().map(|(i, s)| (s.name.clone(), Id(i as u32))).collect(),
            manifest,
            slots,
            rev: AtomicU64::new(0),
            news: AtomicBool::new(false),
            writer: Mutex::new(()),
            control: Mutex::new(control),
            timed: Queue::new(),
            listeners: RwLock::new(Vec::new()),
            wake: RwLock::new(None),
            formats: RwLock::new(HashMap::new()),
            telling: Mutex::new(()),
        }))
    }

    pub fn manifest(&self) -> &Manifest {
        &self.manifest
    }

    /// The id of a value, trigger or hold.
    pub fn id(&self, name: &str) -> Option<Id> {
        self.ids.get(name).copied()
    }
    pub fn name(&self, id: Id) -> &str {
        &self.slot(id).name
    }
    pub fn is_trigger(&self, id: Id) -> bool {
        matches!(self.slot(id).kind, Kind::Trigger)
    }
    pub fn is_hold(&self, id: Id) -> bool {
        matches!(self.slot(id).kind, Kind::Hold)
    }
    /// Is it a parameter in Live?
    pub fn is_automate(&self, id: Id) -> bool {
        self.slot(id).automate
    }

    fn slot(&self, id: Id) -> &Slot {
        &self.slots[id.0 as usize]
    }

    // ---- audio thread ----

    /// The value as a number: a choice as its index, a bool or hold as 0 or 1. 0 for text, lists and the like.
    pub fn get(&self, id: Id) -> f64 {
        let s = self.slot(id);
        match s.kind {
            Kind::Plain => f64::from_bits(s.bits.load(Acquire)),
            Kind::Hold => f64::from(s.count.load(Acquire) != 0),
            Kind::Big | Kind::Trigger => 0.0,
        }
    }

    /// The same as a switch: is it on?
    pub fn is_on(&self, id: Id) -> bool {
        self.get(id) != 0.0
    }

    /// The plugin itself changes a bool, int, number or choice. Moved to the nearest allowed value; NaN is ignored.
    /// Live isn't told: from the audio thread a parameter goes to Live with the output changes of the block.
    /// Nothing happens for triggers, holds, text, lists and the like.
    pub fn set(&self, id: Id, v: f64) {
        self.set_number(id, v, Origin::Plugin);
    }

    /// As [`set`](Self::set) for a parameter that moved in Live. For a hold the same as [`hold_live`](Self::hold_live).
    pub fn set_from_live(&self, id: Id, v: f64) {
        if self.is_hold(id) {
            self.hold_live(id, v >= 0.5);
        } else {
            self.set_number(id, v, Origin::Live);
        }
    }

    /// The parameter in Live holds or lets go. It is one holder beside those in Padlane.
    pub fn hold_live(&self, id: Id, on: bool) {
        if !self.is_hold(id) {
            return;
        }
        let s = self.slot(id);
        let before = if on { s.count.fetch_or(LIVE, AcqRel) } else { s.count.fetch_and(!LIVE, AcqRel) };
        // It changed only if nobody else holds it.
        if before & !LIVE == 0 && (before != 0) != on {
            self.changed(s, Origin::Live);
        }
    }

    /// How often a hold was pressed from outside Live since the last call. So a tap that was shorter than a block
    /// isn't lost: the hold is off, but there was a press.
    pub fn take_presses(&self, id: Id) -> u32 {
        self.slot(id).presses.swap(0, AcqRel)
    }

    fn set_number(&self, id: Id, v: f64, origin: Origin) {
        let s = self.slot(id);
        if !matches!(s.kind, Kind::Plain) || !v.is_finite() {
            return;
        }
        let v = s.nearest(v);
        if f64::from_bits(s.bits.swap(v.to_bits(), AcqRel)) != v {
            self.changed(s, origin);
        }
    }

    /// After a value was written. The order matters: whoever sees the new `rev` sees the new `seq`, and whoever sees
    /// the new `seq` sees the new value. So a reader never misses a change.
    fn changed(&self, s: &Slot, origin: Origin) {
        s.seq.fetch_add(1, AcqRel);
        self.rev.fetch_add(1, AcqRel);
        s.news.fetch_or(1 << origin as u8, AcqRel);
        self.news.store(true, Release);
    }

    /// Presses a trigger. From any thread.
    pub fn trigger(&self, id: Id) {
        if self.is_trigger(id) {
            self.slot(id).count.fetch_add(1, AcqRel);
        }
    }

    /// How often the trigger was pressed since the last call. Every press is reported exactly once.
    pub fn take_triggers(&self, id: Id) -> u32 {
        if self.is_trigger(id) { self.slot(id).count.swap(0, AcqRel) } else { 0 }
    }

    /// The next thing that was sent ahead for a beat, in the order sent. Whoever takes it keeps it until the song is
    /// there and then calls [`act`](Self::act), or [`forget`](Self::forget). Only one thread may take.
    pub fn take_timed(&self) -> Option<Timed> {
        self.timed.take()
    }

    /// Was it dropped since it was sent? Then it only has to be [forgotten](Self::forget).
    pub fn is_void(&self, t: &Timed) -> bool {
        self.timed.is_void(t)
    }

    /// The song is there: a value changes, a hold is pressed or let go. A trigger is up to the caller. False if it was
    /// dropped in the meantime.
    pub fn act(&self, t: &Timed) -> bool {
        let valid = !self.is_void(t);
        match t.what {
            _ if !valid => {}
            What::Set(v) => self.set_number(t.id, v, Origin::Host),
            What::Trigger => {}
            What::Hold { finger, turn, on } => {
                if self.timed.turn_finger(finger, turn, on) {
                    self.count_holder(t.id, on);
                }
            }
        }
        self.timed.free(t);
        valid
    }

    /// Gives its place back without doing it.
    pub fn forget(&self, t: &Timed) {
        self.timed.free(t);
    }

    /// Counts up with every change of a value.
    pub fn rev(&self) -> u64 {
        self.rev.load(Acquire)
    }

    /// From the real value to 0..1, as Live keeps parameters. A choice goes by its index, `log` logarithmically.
    pub fn to_normal(&self, id: Id, v: f64) -> f64 {
        let (min, max, log) = self.slot(id).span();
        if max <= min || v.is_nan() {
            return 0.0;
        }
        let v = v.clamp(min, max);
        if log { (v / min).ln() / (max / min).ln() } else { (v - min) / (max - min) }
    }

    /// From 0..1 to the nearest allowed value.
    pub fn from_normal(&self, id: Id, n: f64) -> f64 {
        let s = self.slot(id);
        let (min, max, log) = s.span();
        let n = if n.is_nan() { 0.0 } else { n.clamp(0.0, 1.0) };
        s.nearest(if log { min * (max / min).powf(n) } else { min + n * (max - min) })
    }

    // ---- control side: reading ----

    /// The value with its type. A hold is a `Bool`, a trigger `Null`.
    pub fn value(&self, id: Id) -> Value {
        self.read(id.0 as usize, &lock(&self.control))
    }

    fn read(&self, i: usize, c: &Control) -> Value {
        let s = &self.slots[i];
        match s.kind {
            Kind::Plain => from_number(&s.ty, self.get(Id(i as u32))),
            Kind::Big => c.big[i].as_ref().map_or(Value::Null, |v| (**v).clone()),
            Kind::Hold => Value::Bool(self.is_on(Id(i as u32))),
            Kind::Trigger => Value::Null,
        }
    }

    /// Display text of any value it could have: "50 %", "1/8", "On".
    pub fn to_text(&self, id: Id, v: f64) -> String {
        let s = self.slot(id);
        match &s.ty {
            Type::Int(range) | Type::Number(range) => match self.format(id) {
                // The author's code. A panic there must not reach whoever asks, such as the connection's thread.
                Some(own) => catch_unwind(AssertUnwindSafe(|| own(v))).unwrap_or_else(|_| default_text(range, v)),
                None => default_text(range, v),
            },
            Type::Choice { options } => options[s.nearest(v) as usize].clone(),
            _ => if v >= 0.5 { "On" } else { "Off" }.into(),
        }
    }

    /// What somebody typed, as an allowed value: "50 %", "50", "1/8", "on". `None` if it can't be understood.
    pub fn from_text(&self, id: Id, text: &str) -> Option<f64> {
        let s = self.slot(id);
        let text = text.trim();
        let v = match &s.ty {
            Type::Int(range) | Type::Number(range) => {
                let end = text.find(|c: char| !(c.is_ascii_digit() || "+-.".contains(c))).unwrap_or(text.len());
                let typed: f64 = text[..end].parse().ok()?;
                if self.format(id).is_some() { typed } else { typed / shown_factor(range) }
            }
            Type::Choice { options } => options.iter().position(|o| o.eq_ignore_ascii_case(text))? as f64,
            _ => match text.to_ascii_lowercase().as_str() {
                "on" | "1" | "true" => 1.0,
                "off" | "0" | "false" => 0.0,
                _ => return None,
            },
        };
        Some(s.nearest(v))
    }

    fn format(&self, id: Id) -> Option<Format> {
        self.formats.read().unwrap_or_else(|e| e.into_inner()).get(&id).cloned()
    }

    /// Own display text for an `int` or `number`, for example "-6.0 dB".
    pub fn set_format(&self, id: Id, format: impl Fn(f64) -> String + Send + Sync + 'static) {
        self.formats.write().unwrap_or_else(|e| e.into_inner()).insert(id, Arc::new(format));
    }

    fn texts(&self, values: &BTreeMap<String, Value>) -> BTreeMap<String, String> {
        let text = |(name, v): (&String, &Value)| Some((name.clone(), self.to_text(self.id(name)?, v.as_f64()?)));
        values.iter().filter_map(text).collect()
    }

    /// The whole state.
    pub fn state(&self) -> State {
        self.snapshot(&mut Cursor::default())
    }

    /// The whole state; `cursor` then stands at it.
    pub fn snapshot(&self, cursor: &mut Cursor) -> State {
        *cursor = Cursor { rev: 0, seen: vec![u64::MAX; self.slots.len()] };
        let (rev, values) = self.collect(cursor);
        State { rev, text: self.texts(&values), values }
    }

    /// Everything that changed since `cursor`, merged; `None` if nothing did. The cursor moves on.
    pub fn changes_since(&self, cursor: &mut Cursor) -> Option<Delta> {
        if cursor.seen.is_empty() {
            cursor.seen = vec![0; self.slots.len()];
        }
        if self.rev() == cursor.rev {
            return None;
        }
        let base = cursor.rev;
        let (rev, set) = self.collect(cursor);
        Some(Delta { base, rev, text: self.texts(&set), set })
    }

    fn collect(&self, cursor: &mut Cursor) -> (u64, BTreeMap<String, Value>) {
        let mut out = BTreeMap::new();
        let c = lock(&self.control);
        // The audio thread may go on changing values meanwhile. `rev` is read first, so everything up to it is in
        // `out`; a later change may be in it too. One more round then usually makes both fit exactly.
        for _ in 0..8 {
            cursor.rev = self.rev();
            for (i, s) in self.slots.iter().enumerate() {
                let seq = s.seq.load(Acquire);
                if seq != cursor.seen[i] && !matches!(s.kind, Kind::Trigger) {
                    out.insert(s.name.clone(), self.read(i, &c));
                }
                cursor.seen[i] = seq;
            }
            if self.rev() == cursor.rev {
                break;
            }
        }
        (cursor.rev, out)
    }

    // ---- control side: changing ----

    /// Somebody in Padlane sets values: all of them or none. Numbers move to the nearest allowed value.
    /// Answers what was really taken.
    pub fn set_many(&self, values: &BTreeMap<String, Value>, gesture: Gesture) -> Result<State, PluginError> {
        let writer = lock(&self.writer);
        let taken = self.taken(values)?;
        let mut c = lock(&self.control);
        for (id, v) in &taken {
            self.write(&mut c, *id, v, Origin::Host, gesture);
        }
        let rev = self.rev();
        drop(c);
        drop(writer);
        self.done();
        Ok(self.answer(rev, taken))
    }

    /// As [`set_many`](Self::set_many), but the values change when the song reaches `beat`: the audio thread does it.
    /// Only for bool, int, number and choice. Each value takes one of the [`MAX_TIMED`] places.
    pub fn set_many_at(&self, values: &BTreeMap<String, Value>, beat: f64) -> Result<State, PluginError> {
        let _writer = lock(&self.writer);
        let taken = self.taken(values)?;
        if let Some((id, _)) = taken.iter().find(|(id, _)| !matches!(self.slot(*id).kind, Kind::Plain)) {
            let why = format!("{} can't wait for a beat: only bool, int, number and choice can.", self.name(*id));
            return Err(PluginError::new(Code::BadArgs, why));
        }
        self.timed.room(taken.len())?;
        for (id, v) in &taken {
            self.timed.put(*id, beat, What::Set(to_number(&self.slot(*id).ty, v)));
        }
        Ok(self.answer(self.rev(), taken))
    }

    /// Presses a trigger when the song reaches `beat`.
    pub fn trigger_at(&self, id: Id, beat: f64) -> Result<u64, PluginError> {
        let _writer = lock(&self.writer);
        self.timed.room(1)?;
        self.timed.put(id, beat, What::Trigger);
        Ok(self.rev())
    }

    fn answer(&self, rev: u64, taken: Vec<(Id, Value)>) -> State {
        let values = taken.into_iter().map(|(id, v)| (self.name(id).to_string(), v)).collect();
        State { rev, text: self.texts(&values), values }
    }

    /// Checks what somebody in Padlane wants to set.
    fn taken(&self, values: &BTreeMap<String, Value>) -> Result<Vec<(Id, Value)>, PluginError> {
        let mut taken = Vec::new();
        for (name, v) in values {
            let Some(id) = self.id(name) else {
                return Err(PluginError::new(Code::UnknownName, format!("There is no value \"{name}\".")));
            };
            let s = self.slot(id);
            if s.read_only {
                let why = match s.kind {
                    Kind::Trigger => "is a trigger; press it with trigger",
                    Kind::Hold => "is a hold; use hold",
                    _ => "is read-only",
                };
                return Err(PluginError::new(Code::ReadOnly, format!("{name} {why}.")));
            }
            taken.push((id, self.checked(s, v)?));
        }
        Ok(taken)
    }

    /// The plugin changes one value in one step: nobody else can change it between reading and writing. Read-only
    /// values are allowed. Returns the new `rev`. An error, or a panic in `change`, leaves the value as it was.
    ///
    /// `change` may read the store but must not change it: that would wait forever.
    pub fn update(&self, id: Id, change: impl FnOnce(&mut Value)) -> Result<u64, PluginError> {
        let writer = lock(&self.writer);
        let s = self.slot(id);
        if matches!(s.kind, Kind::Trigger | Kind::Hold) {
            return Err(PluginError::new(Code::ReadOnly, format!("{} is no value.", s.name)));
        }
        let mut v = self.value(id);
        change(&mut v);
        let v = self.checked(s, &v)?;
        let mut c = lock(&self.control);
        self.write(&mut c, id, &v, Origin::Plugin, Gesture::Whole);
        let rev = self.rev();
        drop(c);
        drop(writer);
        self.done();
        Ok(rev)
    }

    /// The plugin sets one value of any type. See [`update`](Self::update).
    pub fn put(&self, id: Id, v: impl Into<Value>) -> Result<u64, PluginError> {
        self.update(id, |old| *old = v.into())
    }

    fn checked(&self, s: &Slot, v: &Value) -> Result<Value, PluginError> {
        let v = s.ty.take(v, Fit::Nearest, &s.name)?;
        if matches!(s.kind, Kind::Big) && v.to_json().to_string().len() > MAX_VALUE_BYTES {
            return Err(PluginError::new(Code::TooLarge, format!("{} is larger than 64 KB.", s.name)));
        }
        Ok(v)
    }

    /// Writes a checked value and notes what Live has to know.
    fn write(&self, c: &mut Control, id: Id, v: &Value, origin: Origin, gesture: Gesture) {
        let s = self.slot(id);
        match s.kind {
            Kind::Big => {
                let old = &mut c.big[id.0 as usize];
                if old.as_deref() != Some(v) {
                    *old = Some(Arc::new(v.clone()));
                    self.changed(s, origin);
                }
            }
            _ => self.set_number(id, to_number(&s.ty, v), origin),
        }
        if s.automate && origin != Origin::Load {
            let was_open = c.gestures.contains(&id);
            let mut tell = |edit| c.edits.push(LiveEdit { id, edit });
            if !was_open {
                tell(Edit::Begin);
            }
            tell(Edit::Change(to_number(&s.ty, v)));
            if gesture == Gesture::End || (gesture == Gesture::Whole && !was_open) {
                tell(Edit::End);
                c.gestures.remove(&id);
            } else {
                c.gestures.insert(id);
            }
        }
    }

    /// The values whose gesture is open.
    pub fn open_gestures(&self) -> Vec<Id> {
        lock(&self.control).gestures.iter().copied().collect()
    }

    /// Ends the open gestures of these values.
    pub fn end_gestures(&self, ids: &[Id]) {
        let mut c = lock(&self.control);
        for &id in ids {
            if c.gestures.remove(&id) {
                c.edits.push(LiveEdit { id, edit: Edit::End });
            }
        }
    }

    /// What Live has to be told, in order: call it on Live's main thread and pass everything on.
    pub fn take_live_edits(&self) -> Vec<LiveEdit> {
        std::mem::take(&mut lock(&self.control).edits)
    }

    /// `by` presses or releases a hold from outside Live. Pressing twice or releasing an unknown `by` changes nothing.
    /// A release also drops what `by` has waiting for a beat.
    pub fn hold(&self, id: Id, by: &str, on: bool) -> Result<u64, PluginError> {
        self.check_holder(id, by)?;
        let mut c = lock(&self.control);
        self.tidy_fingers(&mut c);
        let key = (id, by.to_string());
        let changed = match c.fingers.iter().position(|f| f.as_ref() == Some(&key)) {
            Some(finger) if on => self.timed.press(finger),
            Some(finger) => self.timed.let_go(finger),
            None if on => c.holders.insert(key),
            None => c.holders.remove(&key),
        };
        if changed {
            if on {
                self.slot(id).presses.fetch_add(1, AcqRel);
            }
            self.count_holder(id, on);
        }
        let rev = self.rev();
        drop(c);
        self.done();
        Ok(rev)
    }

    /// As [`hold`](Self::hold), when the song reaches `beat`.
    pub fn hold_at(&self, id: Id, by: &str, on: bool, beat: f64) -> Result<u64, PluginError> {
        self.check_holder(id, by)?;
        let _writer = lock(&self.writer);
        let mut c = lock(&self.control);
        self.timed.room(1)?;
        self.tidy_fingers(&mut c);
        let key = (id, by.to_string());
        let known = c.fingers.iter().position(|f| f.as_ref() == Some(&key));
        // Every finger that is left has something waiting, and there is room for one more: so one is free.
        let Some(finger) = known.or_else(|| c.fingers.iter().position(Option::is_none)) else {
            return Err(PluginError::new(Code::Busy, "Too many fingers wait for a beat."));
        };
        if known.is_none() {
            self.timed.start(finger, c.holders.remove(&key));
            c.fingers[finger] = Some(key);
        }
        self.timed.put(id, beat, What::Hold { finger, turn: self.timed.turn(finger), on });
        Ok(self.rev())
    }

    fn check_holder(&self, id: Id, by: &str) -> Result<(), PluginError> {
        if !self.is_hold(id) {
            return Err(PluginError::new(Code::UnknownName, format!("{} is no hold.", self.name(id))));
        }
        if !(1..=64).contains(&by.chars().count()) {
            return Err(PluginError::new(Code::Range, "by must have 1 to 64 characters."));
        }
        Ok(())
    }

    /// Fingers with nothing waiting any more become ordinary holders again.
    fn tidy_fingers(&self, c: &mut Control) {
        let Control { fingers, holders, .. } = c;
        for (i, f) in fingers.iter_mut().enumerate().filter(|(i, _)| self.timed.is_idle(*i)) {
            if let Some(key) = f.take().filter(|_| self.timed.is_on(i)) {
                holders.insert(key);
            }
        }
    }

    /// Everybody outside Live lets go of everything, and what waits for a beat is dropped: the connection broke or
    /// offline rendering starts.
    pub fn release_all_remote(&self) {
        let mut c = lock(&self.control);
        self.timed.drop_all();
        for (id, _) in std::mem::take(&mut c.holders) {
            self.count_holder(id, false);
        }
        for (i, f) in c.fingers.iter().enumerate() {
            if let Some((id, _)) = f.as_ref().filter(|_| self.timed.let_go(i)) {
                self.count_holder(*id, false);
            }
        }
        drop(c);
        self.done();
    }

    /// Forgets the presses from outside Live that the audio thread hasn't looked at yet. When offline rendering
    /// starts: a tap just before must not end up in the file. Live's own automation doesn't come this way.
    pub fn forget_presses(&self) {
        for s in &self.slots {
            match s.kind {
                Kind::Trigger => s.count.store(0, Release),
                Kind::Hold => s.presses.store(0, Release),
                _ => {}
            }
        }
    }

    fn count_holder(&self, id: Id, more: bool) {
        let s = self.slot(id);
        let before = if more { s.count.fetch_add(1, AcqRel) } else { s.count.fetch_sub(1, AcqRel) };
        if before == if more { 0 } else { 1 } {
            self.changed(s, Origin::Host);
        }
    }

    // ---- listeners ----

    /// `listener` is called after a change, with what changed and who did it. It runs on the thread that made the
    /// change, or for changes on the audio thread on the one that calls [`tell`](Self::tell) next. Read the value
    /// from the store: several changes may come as one call, and the last call always sees the newest value.
    pub fn on_change(&self, listener: impl Fn(Id, Origin) + Send + Sync + 'static) {
        self.listeners.write().unwrap_or_else(|e| e.into_inner()).push(Arc::new(listener));
    }

    /// The connection to Padlane is woken with this after every change on the control side. There is only one.
    pub fn set_wake(&self, wake: Option<Arc<dyn Fn() + Send + Sync>>) {
        *self.wake.write().unwrap_or_else(|e| e.into_inner()) = wake;
    }

    fn done(&self) {
        self.tell();
        let wake = self.wake.read().unwrap_or_else(|e| e.into_inner()).clone();
        if let Some(wake) = wake {
            wake();
        }
    }

    /// Tells the listeners what they don't know yet. Call it regularly on the control side: the audio thread can't.
    pub fn tell(&self) {
        while self.news.load(Acquire) {
            // Somebody is at it, maybe a listener further up on this thread: they look again when they are done.
            let _telling = match self.telling.try_lock() {
                Ok(guard) => guard,
                Err(TryLockError::Poisoned(e)) => e.into_inner(),
                Err(TryLockError::WouldBlock) => return,
            };
            self.news.store(false, Release);
            let listeners = self.listeners.read().unwrap_or_else(|e| e.into_inner()).clone();
            for (i, s) in self.slots.iter().enumerate() {
                let news = s.news.swap(0, AcqRel);
                for origin in ORIGINS.into_iter().filter(|o| news & (1 << *o as u8) != 0) {
                    listeners.iter().for_each(|l| l(Id(i as u32), origin));
                }
            }
        }
    }

    // ---- saving ----

    /// The state for the set, as JSON. Values with `save = false` are left out. What a newer version of the plugin
    /// saved and this one doesn't know is kept.
    pub fn save(&self) -> String {
        let _writer = lock(&self.writer);
        let c = lock(&self.control);
        let mut values = c.strangers.clone();
        for (i, s) in self.slots.iter().enumerate().filter(|(_, s)| s.save) {
            let v = match c.originals.get(&i) {
                Some((original, seq)) if *seq == s.seq.load(Acquire) => original.clone(),
                _ => self.read(i, &c).to_json(),
            };
            values.insert(s.name.clone(), v);
        }
        let mut o = c.extra.clone();
        o.entry("state").or_insert_with(|| 1.into());
        o.insert("values".into(), values.into());
        Json::Object(o).to_string()
    }

    /// Loads what [`save`](Self::save) wrote, also from another version of the plugin. Values that are missing or
    /// don't fit get their default. Nothing changes if it is no saved state at all.
    pub fn load(&self, saved: &str) -> Result<(), PluginError> {
        let bad = |why: String| PluginError::new(Code::BadJson, format!("This is no saved state: {why}."));
        let mut extra = match serde_json::from_str(saved) {
            Ok(Json::Object(o)) => o,
            Ok(_) => return Err(bad("it must be an object".into())),
            Err(e) => return Err(bad(e.to_string())),
        };
        let Some(Json::Object(mut strangers)) = extra.remove("values") else { return Err(bad("values is missing".into())) };
        let writer = lock(&self.writer);
        let mut c = lock(&self.control);
        c.originals.clear();
        for (i, s) in self.slots.iter().enumerate() {
            let saved = strangers.remove(&s.name);
            if !s.save {
                continue;
            }
            let raw = saved.as_ref().map(Value::from_json);
            let taken = raw.as_ref().and_then(|raw| s.ty.take(raw, Fit::Load, &s.name).ok());
            let v = taken.unwrap_or_else(|| s.first.clone());
            self.write(&mut c, Id(i as u32), &v, Origin::Load, Gesture::Whole);
            if let Some(saved) = saved.filter(|j| Value::from_json(j) != Value::from_json(&v.to_json())) {
                c.originals.insert(i, (saved, s.seq.load(Acquire)));
            }
        }
        c.strangers = strangers;
        c.extra = extra;
        drop(c);
        drop(writer);
        self.done();
        Ok(())
    }

    /// A field of the saved state beside the values, for the shell: the instance id, the label.
    pub fn extra(&self, key: &str) -> Option<Json> {
        lock(&self.control).extra.get(key).cloned()
    }

    /// Saves a field beside the values. `state` and `values` are taken.
    pub fn set_extra(&self, key: &str, v: Json) {
        assert!(key != "state" && key != "values", "{key} belongs to the store");
        lock(&self.control).extra.insert(key.into(), v);
    }
}

fn to_number(ty: &Type, v: &Value) -> f64 {
    match (ty, v) {
        (Type::Choice { options }, Value::Text(s)) => options.iter().position(|o| o == s).unwrap_or(0) as f64,
        (_, Value::Bool(b)) => f64::from(*b),
        _ => v.as_f64().unwrap_or(0.0),
    }
}

fn from_number(ty: &Type, x: f64) -> Value {
    match ty {
        Type::Bool => Value::Bool(x != 0.0),
        Type::Int(_) => Value::Int(x as i64),
        Type::Choice { options } => Value::Text(options[x as usize].clone()),
        _ => Value::Number(x),
    }
}

/// "50 %", "61.5 %", "440 Hz", "3": as many decimals as the step needs, without zeros at the end.
fn default_text(range: &crate::Range, v: f64) -> String {
    let unit = range.unit.as_deref().unwrap_or("");
    let factor = shown_factor(range);
    let (x, step) = (v * factor, range.step.map(|s| s * factor));
    let decimals = match step {
        Some(step) => (0..4).find(|d| ((step * 10f64.powi(*d)).fract() - 0.5).abs() > 0.4999).unwrap_or(4),
        None if unit == "%" || x.abs() >= 100.0 => 1,
        None => 2,
    };
    let scale = 10f64.powi(decimals);
    let number = json_number((x * scale).round() / scale).to_string();
    if unit.is_empty() { number } else { format!("{number} {unit}") }
}

/// 0.5 is shown as "50 %" if the value goes up to 1.
fn shown_factor(range: &crate::Range) -> f64 {
    if range.unit.as_deref() == Some("%") && range.max.is_some_and(|m| m <= 1.0) { 100.0 } else { 1.0 }
}
