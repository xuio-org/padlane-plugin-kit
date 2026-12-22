use crate::manifest::{Range, Type};
use crate::{Code, PluginError, MAX_WHOLE};
use base64::{engine::general_purpose::STANDARD, Engine};
use serde_json::{Map, Value as Json};
use std::collections::BTreeMap;
use std::ops::Index;

/// One value of any type. A choice is the `Text` of its option, a colour is `Text` like `"#3366FF"`.
#[derive(Clone, Debug, PartialEq, Default)]
pub enum Value {
    #[default]
    Null,
    Bool(bool),
    Int(i64),
    Number(f64),
    Text(String),
    List(Vec<Value>),
    Object(BTreeMap<String, Value>),
    Wave(Wave),
}

/// A waveform to show: the lowest and highest level of each column and channel.
#[derive(Clone, Debug, PartialEq)]
pub struct Wave {
    /// Length in beats.
    pub beats: f64,
    pub columns: usize,
    /// Lowest, highest; channel after channel; column after column. -127 to 127 = -1.0 to 1.0.
    pub data: Vec<i8>,
}

impl Wave {
    /// From (lowest, highest) pairs: column 0 channel 0, column 0 channel 1, column 1 channel 0, …
    pub fn from_levels(beats: f64, channels: usize, levels: &[(f32, f32)]) -> Self {
        let byte = |x: f32| (x.clamp(-1.0, 1.0) * 127.0).round() as i8;
        Wave {
            beats,
            columns: levels.len() / channels.max(1),
            data: levels.iter().flat_map(|&(low, high)| [byte(low), byte(high)]).collect(),
        }
    }

    fn from_object(o: &BTreeMap<String, Value>) -> Option<Self> {
        let bytes = STANDARD.decode(o.get("data")?.as_str()?).ok()?;
        Some(Wave {
            beats: o.get("beats")?.as_f64()?,
            columns: usize::try_from(o.get("columns")?.as_i64()?).ok()?,
            data: bytes.into_iter().map(|b| b as i8).collect(),
        })
    }
}

/// What happens to a value that has the right type but doesn't fit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fit {
    /// Numbers move to the nearest allowed value (contract section 6, `set`).
    Nearest,
    /// Numbers out of range are refused (arguments, defaults).
    Strict,
    /// As `Nearest`; objects may lack fields or have too many (saved by another version of the plugin).
    Load,
}

/// A JSON number; whole numbers without ".0". NaN and infinity never get this far; they would become 0.
pub(crate) fn json_number(x: f64) -> Json {
    if x.fract() == 0.0 && x.abs() <= MAX_WHOLE {
        Json::from(x as i64)
    } else {
        Json::from(if x.is_finite() { x } else { 0.0 })
    }
}

static NULL: Value = Value::Null;

impl Value {
    pub fn is_null(&self) -> bool {
        *self == Value::Null
    }
    pub fn as_bool(&self) -> Option<bool> {
        if let Value::Bool(b) = self { Some(*b) } else { None }
    }
    /// Whole numbers, also those that came as `3.0`.
    pub fn as_i64(&self) -> Option<i64> {
        match self {
            Value::Int(i) => Some(*i),
            Value::Number(x) if x.fract() == 0.0 && x.abs() <= MAX_WHOLE => Some(*x as i64),
            _ => None,
        }
    }
    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Value::Int(i) => Some(*i as f64),
            Value::Number(x) => Some(*x),
            _ => None,
        }
    }
    pub fn as_str(&self) -> Option<&str> {
        if let Value::Text(s) = self { Some(s) } else { None }
    }
    pub fn as_list(&self) -> Option<&[Value]> {
        if let Value::List(l) = self { Some(l) } else { None }
    }
    pub fn as_object(&self) -> Option<&BTreeMap<String, Value>> {
        if let Value::Object(o) = self { Some(o) } else { None }
    }

    /// An object from its fields.
    pub fn object<K: Into<String>, V: Into<Value>>(fields: impl IntoIterator<Item = (K, V)>) -> Self {
        Value::Object(fields.into_iter().map(|(k, v)| (k.into(), v.into())).collect())
    }

    pub fn to_json(&self) -> Json {
        match self {
            Value::Null => Json::Null,
            Value::Bool(b) => Json::from(*b),
            Value::Int(i) => Json::from(*i),
            Value::Number(x) => json_number(*x),
            Value::Text(s) => Json::from(s.as_str()),
            Value::List(l) => Json::Array(l.iter().map(Value::to_json).collect()),
            Value::Object(o) => Json::Object(o.iter().map(|(k, v)| (k.clone(), v.to_json())).collect()),
            Value::Wave(w) => {
                let bytes: Vec<u8> = w.data.iter().map(|&b| b as u8).collect();
                let mut o = Map::new();
                o.insert("beats".into(), json_number(w.beats));
                o.insert("columns".into(), Json::from(w.columns));
                o.insert("data".into(), Json::from(STANDARD.encode(bytes)));
                Json::Object(o)
            }
        }
    }

    /// As it stands in the JSON; [`Type::take`] then gives it its type.
    pub fn from_json(j: &Json) -> Self {
        match j {
            Json::Null => Value::Null,
            Json::Bool(b) => Value::Bool(*b),
            Json::Number(n) => n.as_i64().map(Value::Int).unwrap_or_else(|| Value::Number(n.as_f64().unwrap_or(0.0))),
            Json::String(s) => Value::Text(s.clone()),
            Json::Array(l) => Value::List(l.iter().map(Value::from_json).collect()),
            Json::Object(o) => Value::Object(o.iter().map(|(k, v)| (k.clone(), Value::from_json(v))).collect()),
        }
    }
}

/// A field of an object or an element of a list; `Null` if there is none.
impl Index<&str> for Value {
    type Output = Value;
    fn index(&self, name: &str) -> &Value {
        self.as_object().and_then(|o| o.get(name)).unwrap_or(&NULL)
    }
}

macro_rules! from {
    ($($t:ty => $x:ident $e:expr),*) => { $(impl From<$t> for Value { fn from($x: $t) -> Self { $e } })* };
}
from!(bool => b Value::Bool(b), i32 => i Value::Int(i.into()), u32 => i Value::Int(i.into()), i64 => i Value::Int(i),
      f32 => x Value::Number(x.into()), f64 => x Value::Number(x), &str => s Value::Text(s.into()), String => s Value::Text(s),
      Wave => w Value::Wave(w));
impl<T: Into<Value>> From<Vec<T>> for Value {
    fn from(l: Vec<T>) -> Self {
        Value::List(l.into_iter().map(Into::into).collect())
    }
}

impl Range {
    /// The nearest allowed value: inside min and max, on a step.
    pub fn nearest(&self, x: f64) -> f64 {
        let (min, max) = (self.min.unwrap_or(f64::NEG_INFINITY), self.max.unwrap_or(f64::INFINITY));
        let x = x.max(min).min(max);
        let Some(step) = self.step.filter(|s| *s > 0.0) else { return x };
        let from = self.min.unwrap_or(0.0);
        let mut n = ((x - from) / step).round();
        if from + n * step > max + step * 1e-9 {
            n -= 1.0; // max is no step
        }
        // 3 steps of 0.1 are 0.3 and not 0.30000000000000004
        let per_one = (1.0 / step).round();
        if per_one >= 1.0 && (per_one * step - 1.0).abs() < 1e-9 {
            (from * per_one + n) / per_one
        } else {
            from + n * step
        }
    }
}

impl Type {
    /// The value if none is given.
    pub fn default_value(&self) -> Value {
        match self {
            Type::Bool => Value::Bool(false),
            Type::Int(r) => Value::Int(r.min.unwrap_or(0.0) as i64),
            Type::Number(r) => Value::Number(r.min.unwrap_or(0.0)),
            Type::Text { .. } => Value::Text(String::new()),
            Type::Choice { options } => Value::Text(options.first().cloned().unwrap_or_default()),
            Type::Color => Value::Text("#000000".into()),
            Type::List { .. } => Value::List(Vec::new()),
            Type::Object { fields } => Value::Object(fields.iter().map(|(n, f)| (n.clone(), f.ty.default_value())).collect()),
            Type::Wave { .. } => Value::Null,
        }
    }

    /// Checks a value against this type and returns it as it is stored. `at` names it in the error.
    pub fn take(&self, v: &Value, fit: Fit, at: &str) -> Result<Value, PluginError> {
        let wrong = |what: &str| Err(PluginError::new(Code::BadArgs, format!("{at} must be {what}.")));
        let range = |msg: String| Err(PluginError::new(Code::Range, msg));
        let number = |r: &Range, x: f64| {
            if fit == Fit::Strict && (r.min.is_some_and(|m| x < m) || r.max.is_some_and(|m| x > m)) {
                let end = |e: Option<f64>| e.map_or("any".into(), |e| e.to_string());
                return Err(PluginError::new(Code::Range, format!("{at} is {x}, allowed is {} to {}.", end(r.min), end(r.max))));
            }
            Ok(if fit == Fit::Strict { x } else { r.nearest(x) })
        };
        match self {
            Type::Bool => match v {
                Value::Bool(_) => Ok(v.clone()),
                _ => wrong("true or false"),
            },
            Type::Int(r) => match v.as_i64() {
                Some(i) if i.unsigned_abs() as f64 <= MAX_WHOLE => Ok(Value::Int(number(r, i as f64)? as i64)),
                _ => wrong("a whole number"),
            },
            Type::Number(r) => match v.as_f64() {
                Some(x) if x.is_finite() => Ok(Value::Number(number(r, x)?)),
                _ => wrong("a number"),
            },
            Type::Text { max_len } => match v.as_str() {
                Some(s) if s.chars().count() > *max_len => range(format!("{at} is longer than {max_len} characters.")),
                Some(_) => Ok(v.clone()),
                None => wrong("a text"),
            },
            Type::Choice { options } => match v.as_str() {
                Some(s) if options.iter().any(|o| o == s) => Ok(v.clone()),
                Some(s) => range(format!("{at} can't be \"{s}\". Allowed: {}.", options.join(", "))),
                None => wrong("one of its options, as a text"),
            },
            Type::Color => match v.as_str() {
                Some(s) if s.len() == 7 && s.starts_with('#') && s[1..].bytes().all(|b| b.is_ascii_hexdigit()) => Ok(v.clone()),
                Some(_) => range(format!("{at} must be a colour like #3366FF.")),
                None => wrong("a colour like #3366FF"),
            },
            Type::List { of, max_len } => match v.as_list() {
                Some(l) if l.len() > *max_len => range(format!("{at} has {} entries, at most {max_len} are allowed.", l.len())),
                Some(l) => {
                    let items = l.iter().enumerate().map(|(i, x)| of.take(x, fit, &format!("{at}[{i}]")));
                    Ok(Value::List(items.collect::<Result<_, _>>()?))
                }
                None => wrong("a list"),
            },
            Type::Object { fields } => {
                let Some(o) = v.as_object() else { return wrong("an object") };
                if let Some(k) = o.keys().find(|k| fit != Fit::Load && !fields.iter().any(|(n, _)| n == *k)) {
                    return Err(PluginError::new(Code::BadArgs, format!("{at} has no field \"{k}\".")));
                }
                let mut out = BTreeMap::new();
                for (name, field) in fields {
                    let x = match o.get(name) {
                        Some(x) => field.ty.take(x, fit, &format!("{at}.{name}"))?,
                        None if fit == Fit::Load => field.ty.default_value(),
                        None => return Err(PluginError::new(Code::BadArgs, format!("{at}.{name} is missing."))),
                    };
                    out.insert(name.clone(), x);
                }
                Ok(Value::Object(out))
            }
            Type::Wave { columns, channels } => {
                let wave = match v {
                    Value::Null => return Ok(Value::Null),
                    Value::Wave(w) => Some(w.clone()),
                    Value::Object(o) => Wave::from_object(o),
                    _ => None,
                };
                match wave {
                    Some(w) if !w.beats.is_finite() || w.beats < 0.0 => range(format!("{at}.beats must be 0 or more.")),
                    Some(w) if w.columns > *columns => range(format!("{at} has {} columns, at most {columns} are allowed.", w.columns)),
                    Some(w) if w.data.len() != w.columns * channels * 2 => {
                        range(format!("{at} has {} bytes, {} columns with {channels} channels need {}.", w.data.len(), w.columns, w.columns * channels * 2))
                    }
                    Some(w) => Ok(Value::Wave(w)),
                    None => wrong("a wave or null"),
                }
            }
        }
    }
}
