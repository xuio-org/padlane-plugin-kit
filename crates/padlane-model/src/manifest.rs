use crate::value::json_number;
use crate::{check, Code, Fit, PluginError, Value};
use serde_json::{Map, Value as Json};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

/// The id of a parameter in Live, made from its name. So the order in the manifest may change, the name may not.
pub fn param_id(name: &str) -> u32 {
    name.bytes().fold(0x811c_9dc5u32, |h, b| (h ^ b as u32).wrapping_mul(0x0100_0193)) & 0x7fff_ffff
}

/// Limits and display of an `int` or `number`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Range {
    pub min: Option<f64>,
    pub max: Option<f64>,
    pub step: Option<f64>,
    pub unit: Option<String>,
    /// A control moves through it logarithmically (frequencies). Needs `min` > 0.
    pub log: bool,
}

/// The type of a value, argument, field or stream.
#[derive(Clone, Debug, PartialEq)]
pub enum Type {
    Bool,
    Int(Range),
    Number(Range),
    Text { max_len: usize },
    Choice { options: Vec<String> },
    Color,
    List { of: Box<Type>, max_len: usize },
    Object { fields: Vec<(String, Field)> },
    Wave { columns: usize, channels: usize },
}

impl Type {
    pub fn int(min: i64, max: i64) -> Self {
        Type::Int(Range { min: Some(min as f64), max: Some(max as f64), ..Range::default() })
    }
    /// A whole number without limits. Not for `values`.
    pub fn any_int() -> Self {
        Type::Int(Range::default())
    }
    pub fn number(min: f64, max: f64) -> Self {
        Type::Number(Range { min: Some(min), max: Some(max), ..Range::default() })
    }
    /// A number without limits. Not for `values`.
    pub fn any_number() -> Self {
        Type::Number(Range::default())
    }
    pub fn text(max_len: usize) -> Self {
        Type::Text { max_len }
    }
    pub fn choice<S: Into<String>>(options: impl IntoIterator<Item = S>) -> Self {
        Type::Choice { options: options.into_iter().map(Into::into).collect() }
    }
    pub fn list(of: Type, max_len: usize) -> Self {
        Type::List { of: Box::new(of), max_len }
    }
    pub fn object<F: Into<Field>>(fields: impl IntoIterator<Item = (&'static str, F)>) -> Self {
        Type::Object { fields: fields.into_iter().map(|(n, f)| (n.into(), f.into())).collect() }
    }
    pub fn wave(columns: usize, channels: usize) -> Self {
        Type::Wave { columns, channels }
    }

    fn range(mut self, change: impl FnOnce(&mut Range)) -> Self {
        match &mut self {
            Type::Int(r) | Type::Number(r) => change(r),
            other => panic!("only int and number have a step, unit or curve, not {other:?}"),
        }
        self
    }
    /// Smallest change. Only for `int` and `number`.
    pub fn step(self, step: f64) -> Self {
        self.range(|r| r.step = Some(step))
    }
    /// Unit in the display text. "%" with a `max` of at most 1 shows 0.5 as "50 %". Only for `int` and `number`.
    pub fn unit(self, unit: &str) -> Self {
        self.range(|r| r.unit = Some(unit.into()))
    }
    /// Controls move logarithmically. Only for `int` and `number`.
    pub fn log(self) -> Self {
        self.range(|r| r.log = true)
    }

    /// Starts the definition of a value of this type.
    pub fn value(self) -> ValueDef {
        self.into()
    }
    /// An argument that must be given.
    pub fn required(self) -> Field {
        Field { required: true, ..self.into() }
    }

    fn name(&self) -> &'static str {
        match self {
            Type::Bool => "bool",
            Type::Int(_) => "int",
            Type::Number(_) => "number",
            Type::Text { .. } => "text",
            Type::Choice { .. } => "choice",
            Type::Color => "color",
            Type::List { .. } => "list",
            Type::Object { .. } => "object",
            Type::Wave { .. } => "wave",
        }
    }

    fn write(&self, o: &mut Map<String, Json>) {
        o.insert("type".into(), self.name().into());
        match self {
            Type::Bool | Type::Color => {}
            Type::Int(r) | Type::Number(r) => {
                for (key, x) in [("min", r.min), ("max", r.max), ("step", r.step)] {
                    // NaN has no JSON; null makes validate() complain instead of hiding it
                    if let Some(x) = x {
                        o.insert(key.into(), if x.is_finite() { json_number(x) } else { Json::Null });
                    }
                }
                put(o, "unit", &r.unit);
                if r.log {
                    o.insert("curve".into(), "log".into());
                }
            }
            Type::Text { max_len } => drop(o.insert("maxLen".into(), (*max_len).into())),
            Type::Choice { options } => drop(o.insert("options".into(), options.clone().into())),
            Type::List { of, max_len } => {
                let mut inner = Map::new();
                of.write(&mut inner);
                o.insert("of".into(), inner.into());
                o.insert("maxLen".into(), (*max_len).into());
            }
            Type::Object { fields } => drop(o.insert("fields".into(), write_fields(fields))),
            Type::Wave { columns, channels } => {
                o.insert("columns".into(), (*columns).into());
                o.insert("channels".into(), (*channels).into());
            }
        }
    }

    /// Only for JSON that `check` found right.
    fn read(j: &Json) -> Self {
        let range = || Range {
            min: j["min"].as_f64(),
            max: j["max"].as_f64(),
            step: j["step"].as_f64(),
            unit: text(&j["unit"]),
            log: j["curve"] == "log",
        };
        let size = |key: &str| j[key].as_f64().unwrap_or(0.0) as usize;
        match j["type"].as_str().unwrap_or("") {
            "int" => Type::Int(range()),
            "number" => Type::Number(range()),
            "text" => Type::text(size("maxLen")),
            "choice" => Type::choice(j["options"].as_array().into_iter().flatten().filter_map(Json::as_str)),
            "color" => Type::Color,
            "list" => Type::list(Type::read(&j["of"]), size("maxLen")),
            "object" => Type::Object { fields: read_fields(&j["fields"]) },
            "wave" => Type::wave(size("columns"), size("channels")),
            _ => Type::Bool,
        }
    }
}

/// A type with a name: an argument, a field of an object, event or anchor.
#[derive(Clone, Debug, PartialEq)]
pub struct Field {
    pub ty: Type,
    /// Only for arguments of commands.
    pub required: bool,
    pub doc: Option<String>,
}

impl Field {
    pub fn doc(mut self, doc: &str) -> Self {
        self.doc = Some(doc.into());
        self
    }
}

impl From<Type> for Field {
    fn from(ty: Type) -> Self {
        Field { ty, required: false, doc: None }
    }
}

/// A value of the plugin: its type and how it behaves.
#[derive(Clone, Debug, PartialEq)]
pub struct ValueDef {
    pub ty: Type,
    pub default: Option<Value>,
    pub label: Option<String>,
    pub doc: Option<String>,
    pub automate: bool,
    pub read_only: bool,
    pub save: bool,
}

impl From<Type> for ValueDef {
    fn from(ty: Type) -> Self {
        ValueDef { ty, default: None, label: None, doc: None, automate: false, read_only: false, save: true }
    }
}

impl ValueDef {
    pub fn default(mut self, v: impl Into<Value>) -> Self {
        self.default = Some(v.into());
        self
    }
    pub fn label(mut self, label: &str) -> Self {
        self.label = Some(label.into());
        self
    }
    pub fn doc(mut self, doc: &str) -> Self {
        self.doc = Some(doc.into());
        self
    }
    /// It is a parameter in Live. Only `bool`, `int`, `number`, `choice`.
    pub fn automate(mut self) -> Self {
        self.automate = true;
        self
    }
    /// Only the plugin itself changes it.
    pub fn read_only(mut self) -> Self {
        self.read_only = true;
        self
    }
    /// Not stored in the set: it starts with its default every time.
    pub fn dont_save(mut self) -> Self {
        self.save = false;
        self
    }
    /// The value a new instance starts with.
    pub fn first_value(&self) -> Value {
        let given = self.default.as_ref().and_then(|d| self.ty.take(d, Fit::Strict, "default").ok());
        given.unwrap_or_else(|| self.ty.default_value())
    }
}

/// A trigger or a hold.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Press {
    pub label: Option<String>,
    pub doc: Option<String>,
    pub automate: bool,
}

impl Press {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn label(mut self, label: &str) -> Self {
        self.label = Some(label.into());
        self
    }
    pub fn doc(mut self, doc: &str) -> Self {
        self.doc = Some(doc.into());
        self
    }
    /// It is a parameter in Live.
    pub fn automate(mut self) -> Self {
        self.automate = true;
        self
    }
}

/// What a command does, so that Padlane knows when to allow it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CommandClass {
    /// Changes nothing.
    Read,
    /// For performing.
    Play,
    /// Changes what is saved.
    Edit,
    /// Touches files.
    File,
}

const COMMAND_CLASSES: [(&str, CommandClass); 4] =
    [("read", CommandClass::Read), ("play", CommandClass::Play), ("edit", CommandClass::Edit), ("file", CommandClass::File)];

#[derive(Clone, Debug, PartialEq)]
pub struct Command {
    pub class: CommandClass,
    pub args: Vec<(String, Field)>,
    pub reply: Vec<(String, Field)>,
    pub doc: Option<String>,
}

impl Command {
    pub fn new(class: CommandClass) -> Self {
        Command { class, args: Vec::new(), reply: Vec::new(), doc: None }
    }
    /// An argument: `Type::int(0, 3)`, or `Type::int(0, 3).required()`.
    pub fn arg(mut self, name: &str, field: impl Into<Field>) -> Self {
        self.args.push((name.into(), field.into()));
        self
    }
    pub fn reply(mut self, name: &str, field: impl Into<Field>) -> Self {
        self.reply.push((name.into(), field.into()));
        self
    }
    pub fn doc(mut self, doc: &str) -> Self {
        self.doc = Some(doc.into());
        self
    }

    /// Checks the arguments of a call. The result is an object; arguments that weren't given are missing in it.
    pub fn check_args(&self, args: &Value) -> Result<Value, PluginError> {
        check_fields("argument", &self.args, args)
    }

    /// Checks what the command answers. `Null` is an answer without data.
    pub fn check_reply(&self, reply: &Value) -> Result<Value, PluginError> {
        check_fields("reply field", &self.reply, reply)
    }
}

fn check_fields(what: &str, fields: &[(String, Field)], given: &Value) -> Result<Value, PluginError> {
    let bad = |msg: String| Err(PluginError::new(Code::BadArgs, msg));
    let empty = BTreeMap::new();
    let given = match given {
        Value::Null => &empty,
        Value::Object(o) => o,
        _ => return bad(format!("There must be an object with every {what}.")),
    };
    if let Some(k) = given.keys().find(|k| !fields.iter().any(|(n, _)| n == *k)) {
        return bad(format!("There is no {what} \"{k}\"."));
    }
    let mut out = BTreeMap::new();
    for (name, field) in fields {
        match given.get(name) {
            Some(v) => drop(out.insert(name.clone(), field.ty.take(v, Fit::Strict, name)?)),
            None if field.required => return bad(format!("The {what} {name} is missing.")),
            None => {}
        }
    }
    Ok(Value::Object(out))
}

/// Something that happened, with its data.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Event {
    pub fields: Vec<(String, Field)>,
    pub doc: Option<String>,
}

impl Event {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn field(mut self, name: &str, field: impl Into<Field>) -> Self {
        self.fields.push((name.into(), field.into()));
        self
    }
    pub fn doc(mut self, doc: &str) -> Self {
        self.doc = Some(doc.into());
        self
    }
}

impl Event {
    /// Checks the data of an event.
    pub fn check(&self, data: &Value) -> Result<Value, PluginError> {
        check_fields("event field", &self.fields, data)
    }
}

/// Unit of an anchor's position.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unit {
    Beats,
    Seconds,
    Ratio,
}

const UNITS: [(&str, Unit); 3] = [("beats", Unit::Beats), ("seconds", Unit::Seconds), ("ratio", Unit::Ratio)];

#[derive(Clone, Debug, PartialEq)]
pub enum StreamKind {
    /// The newest value counts: a level, a position.
    Value(Type),
    /// Something that moves evenly; the tablet draws it itself.
    Anchor { unit: Unit, fields: Vec<(String, Field)> },
    /// A row of `len` points between `min` and `max`, each sent as one byte: a spectrum, an oscilloscope.
    Bins { len: usize, min: f64, max: f64, unit: Option<String> },
}

/// Fast data for display.
#[derive(Clone, Debug, PartialEq)]
pub struct Stream {
    pub kind: StreamKind,
    /// The fastest useful rate, 1 to 60.
    pub hz: f64,
}

impl Stream {
    pub fn new(ty: Type) -> Self {
        Stream { kind: StreamKind::Value(ty), hz: 30.0 }
    }
    pub fn anchor(unit: Unit) -> Self {
        Stream { kind: StreamKind::Anchor { unit, fields: Vec::new() }, hz: 30.0 }
    }
    /// `len` points (1 to 1024) between `min` and `max`. For a spectrum -90 to 0 with the unit "dB", for an
    /// oscilloscope -1 to 1.
    pub fn bins(len: usize, min: f64, max: f64) -> Self {
        Stream { kind: StreamKind::Bins { len, min, max, unit: None }, hz: 30.0 }
    }
    /// The unit of the points. Only for bins; a number has its own in its [`Type`].
    pub fn unit(mut self, text: &str) -> Self {
        match &mut self.kind {
            StreamKind::Bins { unit, .. } => *unit = Some(text.into()),
            _ => panic!("only bins have a unit here"),
        }
        self
    }
    pub fn hz(mut self, hz: f64) -> Self {
        self.hz = hz;
        self
    }
    /// A field that holds until the next anchor. Only for anchors.
    pub fn field(mut self, name: &str, field: impl Into<Field>) -> Self {
        match &mut self.kind {
            StreamKind::Anchor { fields, .. } => fields.push((name.into(), field.into())),
            _ => panic!("only an anchor has fields"),
        }
        self
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Class {
    Effect,
    Instrument,
}

/// Everything a plugin has. Built once, never changed while the plugin runs.
///
/// ```
/// use padlane_model::*;
/// let m = Manifest::new("org.example.gain", "Gain", "0.1.0", Class::Effect)
///     .value("gain", Type::number(0.0, 1.0).unit("%").value().default(0.5).automate().label("Gain"))
///     .trigger("reset", Press::new().automate())
///     .stream("level", Stream::new(Type::number(0.0, 4.0)));
/// assert_eq!(m.validate(), Ok(()));
/// ```
#[derive(Clone, Debug, PartialEq)]
pub struct Manifest {
    pub kind: String,
    pub name: String,
    pub version: String,
    pub vendor: Option<String>,
    pub class: Class,
    pub values: Vec<(String, ValueDef)>,
    pub triggers: Vec<(String, Press)>,
    pub holds: Vec<(String, Press)>,
    pub commands: Vec<(String, Command)>,
    pub events: Vec<(String, Event)>,
    pub streams: Vec<(String, Stream)>,
}

impl Manifest {
    /// `kind` is a reverse-domain id like `org.example.gain` that never changes.
    pub fn new(kind: &str, name: &str, version: &str, class: Class) -> Self {
        Manifest {
            kind: kind.into(),
            name: name.into(),
            version: version.into(),
            vendor: None,
            class,
            values: Vec::new(),
            triggers: Vec::new(),
            holds: Vec::new(),
            commands: Vec::new(),
            events: Vec::new(),
            streams: Vec::new(),
        }
    }
    pub fn vendor(mut self, vendor: &str) -> Self {
        self.vendor = Some(vendor.into());
        self
    }
    pub fn value(mut self, name: &str, def: impl Into<ValueDef>) -> Self {
        self.values.push((name.into(), def.into()));
        self
    }
    /// Acts once per press.
    pub fn trigger(mut self, name: &str, press: Press) -> Self {
        self.triggers.push((name.into(), press));
        self
    }
    /// On as long as somebody holds it.
    pub fn hold(mut self, name: &str, press: Press) -> Self {
        self.holds.push((name.into(), press));
        self
    }
    pub fn command(mut self, name: &str, command: Command) -> Self {
        self.commands.push((name.into(), command));
        self
    }
    pub fn event(mut self, name: &str, event: Event) -> Self {
        self.events.push((name.into(), event));
        self
    }
    pub fn stream(mut self, name: &str, stream: Stream) -> Self {
        self.streams.push((name.into(), stream));
        self
    }

    pub fn find_command(&self, name: &str) -> Option<&Command> {
        self.commands.iter().find(|(n, _)| n == name).map(|(_, c)| c)
    }
    pub fn find_event(&self, name: &str) -> Option<&Event> {
        self.events.iter().find(|(n, _)| n == name).map(|(_, e)| e)
    }
    pub fn find_stream(&self, name: &str) -> Option<&Stream> {
        self.streams.iter().find(|(n, _)| n == name).map(|(_, s)| s)
    }

    /// The JSON that goes to Padlane. The same manifest always gives the same bytes.
    pub fn to_json(&self) -> String {
        self.to_value().to_string()
    }

    /// SHA-256 (hex) of exactly the bytes of [`to_json`](Self::to_json).
    pub fn sha(&self) -> String {
        Sha256::digest(self.to_json()).iter().map(|b| format!("{b:02x}")).collect()
    }

    /// Checks every rule of the contract. All problems at once, each a sentence that starts with the place.
    pub fn validate(&self) -> Result<(), Vec<String>> {
        let mut problems = check::manifest(&self.to_value());
        // JSON objects can't show a name that was given twice, so this is checked here.
        fn twice<T>(what: &str, list: &[(String, T)], problems: &mut Vec<String>) {
            for (i, (name, _)) in list.iter().enumerate() {
                if list[..i].iter().any(|(n, _)| n == name) {
                    problems.push(format!("{what}.{name}: this name is used twice."));
                }
            }
        }
        twice("values", &self.values, &mut problems);
        twice("triggers", &self.triggers, &mut problems);
        twice("holds", &self.holds, &mut problems);
        twice("commands", &self.commands, &mut problems);
        twice("events", &self.events, &mut problems);
        twice("streams", &self.streams, &mut problems);
        let values = self.values.iter().filter(|(_, v)| v.automate).map(|(n, _)| n);
        let presses = self.triggers.iter().chain(&self.holds).filter(|(_, p)| p.automate).map(|(n, _)| n);
        let mut ids = BTreeMap::new();
        for name in values.chain(presses) {
            if let Some(other) = ids.insert(param_id(name), name).filter(|other| *other != name) {
                problems.push(format!("{name}: {other} would get the same parameter id in Live. Rename one of them."));
            }
        }
        for (name, c) in &self.commands {
            twice(&format!("commands.{name}.args"), &c.args, &mut problems);
            twice(&format!("commands.{name}.reply"), &c.reply, &mut problems);
        }
        for (name, e) in &self.events {
            twice(&format!("events.{name}.fields"), &e.fields, &mut problems);
        }
        for (name, s) in &self.streams {
            if let StreamKind::Anchor { fields, .. } = &s.kind {
                twice(&format!("streams.{name}.fields"), fields, &mut problems);
            } else if !matches!(&s.kind, StreamKind::Value(Type::Number(_)) | StreamKind::Bins { .. }) {
                problems.push(format!("streams.{name}: a plugin can send only numbers, anchors and bins. Use Type::number(..), Stream::anchor(..) or Stream::bins(..)."));
            }
        }
        if problems.is_empty() { Ok(()) } else { Err(problems) }
    }

    /// Reads and checks a manifest. Names keep the order of the text, also those of fields.
    pub fn from_json(json: &str) -> Result<Self, Vec<String>> {
        let j: Json = serde_json::from_str(json).map_err(|e| vec![format!("The manifest is no JSON: {e}.")])?;
        let problems = check::manifest(&j);
        if !problems.is_empty() {
            return Err(problems);
        }
        let flag = |j: &Json, key: &str, other: bool| j[key].as_bool().unwrap_or(other);
        let press = |j: &Json| Press { label: text(&j["label"]), doc: text(&j["doc"]), automate: flag(j, "automate", false) };
        Ok(Manifest {
            kind: text(&j["kind"]).unwrap_or_default(),
            name: text(&j["name"]).unwrap_or_default(),
            version: text(&j["version"]).unwrap_or_default(),
            vendor: text(&j["vendor"]),
            class: if j["class"] == "instrument" { Class::Instrument } else { Class::Effect },
            values: entries(&j["values"], |v| ValueDef {
                ty: Type::read(v),
                default: v.get("default").map(Value::from_json),
                label: text(&v["label"]),
                doc: text(&v["doc"]),
                automate: flag(v, "automate", false),
                read_only: flag(v, "readOnly", false),
                save: flag(v, "save", true),
            }),
            triggers: entries(&j["triggers"], press),
            holds: entries(&j["holds"], press),
            commands: entries(&j["commands"], |c| Command {
                class: COMMAND_CLASSES.iter().find(|(n, _)| c["class"] == *n).map_or(CommandClass::File, |(_, c)| *c),
                args: read_fields(&c["args"]),
                reply: read_fields(&c["reply"]),
                doc: text(&c["doc"]),
            }),
            events: entries(&j["events"], |e| Event { fields: read_fields(&e["fields"]), doc: text(&e["doc"]) }),
            streams: entries(&j["streams"], |s| Stream {
                kind: match UNITS.iter().find(|(n, _)| s["type"] == "anchor" && s["unit"] == *n) {
                    Some((_, unit)) => StreamKind::Anchor { unit: *unit, fields: read_fields(&s["fields"]) },
                    None if s["type"] == "bins" => StreamKind::Bins {
                        len: s["len"].as_f64().unwrap_or(1.0) as usize,
                        min: s["min"].as_f64().unwrap_or(0.0),
                        max: s["max"].as_f64().unwrap_or(1.0),
                        unit: text(&s["unit"]),
                    },
                    None => StreamKind::Value(Type::read(s)),
                },
                hz: s["hz"].as_f64().unwrap_or(30.0),
            }),
        })
    }

    fn to_value(&self) -> Json {
        let mut o = Map::new();
        o.insert("manifest".into(), 1.into());
        o.insert("kind".into(), self.kind.as_str().into());
        o.insert("name".into(), self.name.as_str().into());
        o.insert("version".into(), self.version.as_str().into());
        put(&mut o, "vendor", &self.vendor);
        o.insert("class".into(), if self.class == Class::Effect { "effect" } else { "instrument" }.into());
        let press = |p: &Press, o: &mut Map<String, Json>| {
            put(o, "label", &p.label);
            put(o, "doc", &p.doc);
            flag(o, "automate", p.automate);
        };
        section(&mut o, "values", &self.values, |v, o| {
            v.ty.write(o);
            if let Some(d) = &v.default {
                o.insert("default".into(), d.to_json());
            }
            put(o, "label", &v.label);
            put(o, "doc", &v.doc);
            flag(o, "automate", v.automate);
            flag(o, "readOnly", v.read_only);
            if !v.save {
                o.insert("save".into(), false.into());
            }
        });
        section(&mut o, "triggers", &self.triggers, press);
        section(&mut o, "holds", &self.holds, press);
        section(&mut o, "commands", &self.commands, |c, o| {
            let class = COMMAND_CLASSES.iter().find(|(_, x)| *x == c.class).map_or("file", |(n, _)| n);
            o.insert("class".into(), class.into());
            for (key, fields) in [("args", &c.args), ("reply", &c.reply)] {
                if !fields.is_empty() {
                    o.insert(key.into(), write_fields(fields));
                }
            }
            put(o, "doc", &c.doc);
        });
        section(&mut o, "events", &self.events, |e, o| {
            o.insert("fields".into(), write_fields(&e.fields));
            put(o, "doc", &e.doc);
        });
        section(&mut o, "streams", &self.streams, |s, o| {
            match &s.kind {
                StreamKind::Value(ty) => ty.write(o),
                StreamKind::Anchor { unit, fields } => {
                    o.insert("type".into(), "anchor".into());
                    let unit = UNITS.iter().find(|(_, u)| u == unit).map_or("beats", |(n, _)| n);
                    o.insert("unit".into(), unit.into());
                    o.insert("fields".into(), write_fields(fields));
                }
                StreamKind::Bins { len, min, max, unit } => {
                    o.insert("type".into(), "bins".into());
                    o.insert("len".into(), (*len).into());
                    o.insert("min".into(), json_number(*min));
                    o.insert("max".into(), json_number(*max));
                    put(o, "unit", unit);
                }
            }
            o.insert("hz".into(), json_number(s.hz));
        });
        Json::Object(o)
    }
}

fn text(j: &Json) -> Option<String> {
    j.as_str().map(Into::into)
}

fn put(o: &mut Map<String, Json>, key: &str, text: &Option<String>) {
    if let Some(t) = text {
        o.insert(key.into(), t.as_str().into());
    }
}

fn flag(o: &mut Map<String, Json>, key: &str, on: bool) {
    if on {
        o.insert(key.into(), true.into());
    }
}

fn section<T>(o: &mut Map<String, Json>, key: &str, list: &[(String, T)], write: impl Fn(&T, &mut Map<String, Json>)) {
    let all = list.iter().map(|(name, x)| {
        let mut one = Map::new();
        write(x, &mut one);
        (name.clone(), Json::Object(one))
    });
    o.insert(key.into(), Json::Object(all.collect()));
}

fn entries<T>(j: &Json, read: impl Fn(&Json) -> T) -> Vec<(String, T)> {
    j.as_object().into_iter().flatten().map(|(n, x)| (n.clone(), read(x))).collect()
}

fn write_fields(fields: &[(String, Field)]) -> Json {
    let all = fields.iter().map(|(name, f)| {
        let mut o = Map::new();
        f.ty.write(&mut o);
        flag(&mut o, "required", f.required);
        put(&mut o, "doc", &f.doc);
        (name.clone(), Json::Object(o))
    });
    Json::Object(all.collect())
}

fn read_fields(j: &Json) -> Vec<(String, Field)> {
    entries(j, |f| Field { ty: Type::read(f), required: f["required"] == true, doc: text(&f["doc"]) })
}

/// The type in JSON that `check` found right, for checking a default.
pub(crate) fn read_type(j: &Json) -> Type {
    Type::read(j)
}
