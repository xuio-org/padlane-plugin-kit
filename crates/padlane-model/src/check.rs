//! The rules of a manifest (contract, sections 2 and 3), checked on its JSON: the same rules for one that was
//! built in Rust and one that was read.

use crate::manifest::read_type;
use crate::{Fit, Value, MAX_MANIFEST_BYTES, MAX_VALUE_BYTES, MAX_WHOLE};
use serde_json::{Map, Value as Json};
use std::collections::HashSet;

type Object = Map<String, Json>;

const RESERVED: [&str; 7] = ["connected", "version", "track", "label", "offline", "why", "rev"];
const TYPES: [&str; 8] = ["bool", "int", "number", "text", "choice", "color", "list", "object"];

pub fn manifest(j: &Json) -> Vec<String> {
    let mut c = Check { out: Vec::new() };
    let Some(o) = j.as_object() else { return vec!["The manifest must be a JSON object.".into()] };
    c.manifest(o);
    let bytes = j.to_string().len();
    if bytes > MAX_MANIFEST_BYTES {
        c.bad("manifest", &format!("it has {bytes} bytes, at most {MAX_MANIFEST_BYTES} are allowed"));
    }
    c.out
}

struct Check {
    out: Vec<String>,
}

impl Check {
    fn bad(&mut self, at: &str, what: &str) {
        self.out.push(format!("{at}: {what}."));
    }

    fn only(&mut self, at: &str, o: &Object, known: &[&str]) {
        for k in o.keys().filter(|k| !known.contains(&k.as_str())) {
            self.bad(&join(at, k), "this key is unknown here");
        }
    }

    /// The text under `key`, if it is there; complains about anything that is no text or too long.
    fn text<'a>(&mut self, at: &str, o: &'a Object, key: &str, min: usize, max: usize) -> Option<&'a str> {
        let v = o.get(key)?;
        match v.as_str() {
            Some(s) if (min..=max).contains(&s.chars().count()) => Some(s),
            _ => {
                self.bad(&join(at, key), &format!("must be a text with {min} to {max} characters"));
                None
            }
        }
    }

    fn flag(&mut self, at: &str, o: &Object, key: &str) -> bool {
        match o.get(key) {
            None => false,
            Some(Json::Bool(b)) => *b,
            Some(_) => {
                self.bad(&join(at, key), "must be true or false");
                false
            }
        }
    }

    fn number(&mut self, at: &str, o: &Object, key: &str) -> Option<f64> {
        let v = o.get(key)?;
        if !v.is_number() {
            self.bad(&join(at, key), "must be a number");
        }
        v.as_f64()
    }

    fn size(&mut self, at: &str, o: &Object, key: &str, max: usize) {
        match o.get(key).and_then(Json::as_f64) {
            Some(n) if n.fract() == 0.0 && n >= 1.0 && n <= max as f64 => {}
            _ => self.bad(&join(at, key), &format!("must be given as a whole number from 1 to {max}")),
        }
    }

    fn one_of(&mut self, at: &str, o: &Object, key: &str, allowed: &[&str]) {
        if !o.get(key).and_then(Json::as_str).is_some_and(|s| allowed.contains(&s)) {
            self.bad(&join(at, key), &format!("must be one of {}", allowed.join(", ")));
        }
    }

    /// Every entry of the object under `key`, with its name checked. Returns how many there are.
    fn each(&mut self, at: &str, o: &Object, key: &str, mut check: impl FnMut(&mut Self, &str, &str, &Object)) -> usize {
        let at = join(at, key);
        let entries = match o.get(key) {
            None => return 0,
            Some(Json::Object(entries)) => entries,
            Some(_) => {
                self.bad(&at, "must be an object");
                return 0;
            }
        };
        for (name, x) in entries {
            let at = join(&at, name);
            if !is_name(name) {
                self.bad(&at, "a name starts with a small letter and has only letters and digits, at most 48");
            }
            match x.as_object() {
                Some(x) => check(self, &at, name, x),
                None => self.bad(&at, "must be an object"),
            }
        }
        entries.len()
    }

    fn manifest(&mut self, o: &Object) {
        self.only("", o, &["manifest", "kind", "name", "version", "vendor", "class", "values", "triggers", "holds", "commands", "events", "streams"]);
        if o.get("manifest").and_then(Json::as_f64) != Some(1.0) {
            self.bad("manifest", "must be 1");
        }
        for key in ["kind", "name", "version"] {
            if !o.contains_key(key) {
                self.bad(key, "is missing");
            }
        }
        if self.text("", o, "kind", 1, 100).is_some_and(|k| !is_kind(k)) {
            self.bad("kind", "must be a reverse-domain id in small letters, like org.example.gain");
        }
        self.text("", o, "name", 1, 64);
        if self.text("", o, "version", 1, 1000).is_some_and(|v| !is_version(v)) {
            self.bad("version", "must look like 1.2.3 or 1.2.3-beta.1");
        }
        self.text("", o, "vendor", 0, 64);
        self.one_of("", o, "class", &["effect", "instrument"]);

        let mut names = HashSet::new();
        let mut shared = |c: &mut Self, at: &str, name: &str| {
            if RESERVED.contains(&name) {
                c.bad(at, "this name is reserved");
            }
            if !names.insert(name.to_string()) {
                c.bad(at, "values, triggers and holds share their names, and this one is used twice");
            }
        };
        let mut count = self.each("", o, "values", |c, at, name, v| {
            shared(c, at, name);
            c.value(at, v);
        });
        for key in ["triggers", "holds"] {
            count += self.each("", o, key, |c, at, name, p| {
                shared(c, at, name);
                c.only(at, p, &["label", "doc", "automate"]);
                c.words(at, p);
                c.flag(at, p, "automate");
            });
        }
        self.limit("values", "values, triggers and holds", count, 512);

        let n = self.each("", o, "commands", |c, at, _, cmd| {
            c.only(at, cmd, &["class", "args", "reply", "doc"]);
            c.one_of(at, cmd, "class", &["read", "play", "edit", "file"]);
            c.words(at, cmd);
            for key in ["args", "reply"] {
                c.each(at, cmd, key, |c, at, _, f| c.typ(at, f, 1));
            }
        });
        self.limit("commands", "commands", n, 128);
        let n = self.each("", o, "events", |c, at, _, e| {
            c.only(at, e, &["fields", "doc"]);
            c.words(at, e);
            c.each(at, e, "fields", |c, at, _, f| c.typ(at, f, 1));
        });
        self.limit("events", "events", n, 64);
        let n = self.each("", o, "streams", |c, at, _, s| {
            if c.number(at, s, "hz").is_some_and(|hz| !(1.0..=60.0).contains(&hz)) {
                c.bad(&join(at, "hz"), "must be from 1 to 60");
            }
            if s.get("type").and_then(Json::as_str) == Some("anchor") {
                c.one_of(at, s, "unit", &["beats", "seconds", "ratio"]);
                c.each(at, s, "fields", |c, at, _, f| c.typ(at, f, 1));
            } else if s.get("type").and_then(Json::as_str) == Some("bins") {
                c.size(at, s, "len", 1024);
                match (c.number(at, s, "min"), c.number(at, s, "max")) {
                    (Some(a), Some(b)) if a < b => {}
                    (Some(_), Some(_)) => c.bad(at, "min must be smaller than max"),
                    _ => c.bad(at, "min and max must be given"),
                }
                c.text(at, s, "unit", 0, 8);
                c.text(at, s, "doc", 0, 1000);
            } else {
                c.typ(at, s, 1);
            }
        });
        self.limit("streams", "streams", n, 16);
    }

    fn limit(&mut self, at: &str, what: &str, n: usize, max: usize) {
        if n > max {
            self.bad(at, &format!("there are {n} {what}, at most {max} are allowed"));
        }
    }

    fn words(&mut self, at: &str, o: &Object) {
        self.text(at, o, "label", 0, 64);
        self.text(at, o, "doc", 0, 1000);
    }

    fn value(&mut self, at: &str, o: &Object) {
        let before = self.out.len();
        let ty = o.get("type").and_then(Json::as_str).unwrap_or("");
        let automate = self.flag(at, o, "automate");
        self.flag(at, o, "save");
        self.words(at, o);
        if ty == "wave" {
            self.size(at, o, "columns", 4096);
            if !matches!(o.get("channels").and_then(Json::as_f64), Some(n) if n == 1.0 || n == 2.0) {
                self.bad(&join(at, "channels"), "must be 1 or 2");
            }
            if o.contains_key("readOnly") && !self.flag(at, o, "readOnly") {
                self.bad(&join(at, "readOnly"), "a wave is always read-only");
            }
        } else {
            self.typ(at, o, 1);
            for key in ["min", "max"] {
                if ["int", "number"].contains(&ty) && !o.contains_key(key) {
                    self.bad(&join(at, key), "is missing; numbers under values need min and max");
                }
            }
            if self.flag(at, o, "readOnly") && automate {
                self.bad(at, "can't be automate and readOnly at once");
            }
        }
        if automate && !["bool", "int", "number", "choice"].contains(&ty) {
            self.bad(&join(at, "automate"), "only bool, int, number and choice can be parameters in Live");
        }
        // A default is checked against its type, so only when the type itself is right.
        if let Some(d) = o.get("default").filter(|_| self.out.len() == before) {
            if let Err(e) = read_type(&Json::Object(o.clone())).take(&Value::from_json(d), Fit::Strict, "it") {
                self.bad(&join(at, "default"), e.msg.trim_end_matches('.'));
            }
            if d.to_string().len() > MAX_VALUE_BYTES {
                self.bad(&join(at, "default"), "is larger than 64 KB");
            }
        }
    }

    /// `depth`: the value itself is 1, what is inside it 2, then 3.
    fn typ(&mut self, at: &str, o: &Object, depth: usize) {
        if depth > 3 {
            return self.bad(at, "types can be nested at most 3 deep");
        }
        let ty = o.get("type").and_then(Json::as_str).unwrap_or("");
        if ty == "wave" {
            return self.bad(at, "a wave is only possible directly under values");
        }
        if !TYPES.contains(&ty) {
            return self.bad(&join(at, "type"), &format!("must be one of {}", TYPES.join(", ")));
        }
        self.text(at, o, "doc", 0, 1000);
        self.flag(at, o, "required");
        match ty {
            "int" | "number" => self.range(at, o, ty == "int"),
            "text" => self.size(at, o, "maxLen", 1024),
            "choice" => self.options(at, o),
            "list" => {
                self.size(at, o, "maxLen", 4096);
                match o.get("of").and_then(Json::as_object) {
                    Some(of) => self.typ(&join(at, "of"), of, depth + 1),
                    None => self.bad(&join(at, "of"), "must be given as a type"),
                }
            }
            "object" => {
                if !o.contains_key("fields") {
                    self.bad(&join(at, "fields"), "is missing");
                }
                self.each(at, o, "fields", |c, at, _, f| c.typ(at, f, depth + 1));
            }
            _ => {}
        }
    }

    fn range(&mut self, at: &str, o: &Object, whole: bool) {
        let [min, max, step] = ["min", "max", "step"].map(|key| {
            let x = self.number(at, o, key);
            if whole && x.is_some_and(|x| x.fract() != 0.0 || x.abs() > MAX_WHOLE) {
                self.bad(&join(at, key), "must be a whole number below 2^53");
            }
            x
        });
        if matches!((min, max), (Some(a), Some(b)) if a > b) {
            self.bad(at, "min is larger than max");
        }
        if step.is_some_and(|s| s <= 0.0) {
            self.bad(&join(at, "step"), "must be larger than 0");
        }
        self.text(at, o, "unit", 0, 8);
        if o.contains_key("curve") {
            self.one_of(at, o, "curve", &["linear", "log"]);
            if o["curve"] == "log" && !min.is_some_and(|m| m > 0.0) {
                self.bad(&join(at, "curve"), "log needs a min larger than 0");
            }
        }
    }

    fn options(&mut self, at: &str, o: &Object) {
        let at = join(at, "options");
        let Some(list) = o.get("options").and_then(Json::as_array).filter(|l| (1..=128).contains(&l.len())) else {
            return self.bad(&at, "must be given as a list of 1 to 128 texts");
        };
        let mut seen = HashSet::new();
        for (i, x) in list.iter().enumerate() {
            match x.as_str() {
                Some(s) if (1..=64).contains(&s.chars().count()) => {
                    if !seen.insert(s) {
                        self.bad(&format!("{at}[{i}]"), &format!("\"{s}\" is there twice"));
                    }
                }
                _ => self.bad(&format!("{at}[{i}]"), "must be a text with 1 to 64 characters"),
            }
        }
    }
}

fn join(at: &str, key: &str) -> String {
    if at.is_empty() { key.into() } else { format!("{at}.{key}") }
}

pub fn is_name(s: &str) -> bool {
    s.len() <= 48 && s.starts_with(|c: char| c.is_ascii_lowercase()) && s.bytes().all(|b| b.is_ascii_alphanumeric())
}

fn is_kind(s: &str) -> bool {
    let small = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit();
    let mut parts = s.split('.');
    let first = parts.next().unwrap_or("");
    let rest: Vec<&str> = parts.collect();
    !first.is_empty() && first.bytes().all(small) && !rest.is_empty() && rest.iter().all(|p| !p.is_empty() && p.bytes().all(|b| small(b) || b == b'-'))
}

fn is_version(s: &str) -> bool {
    let (core, extra) = match s.find(['-', '+']) {
        Some(i) => (&s[..i], Some(&s[i + 1..])),
        None => (s, None),
    };
    let numbers: Vec<&str> = core.split('.').collect();
    numbers.len() == 3
        && numbers.iter().all(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
        && extra.map_or(true, |e| !e.is_empty() && e.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-'))
}
