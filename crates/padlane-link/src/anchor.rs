use padlane_model::Value;
use serde_json::{json, Value as Json};

/// The newest value of a stream.
#[derive(Clone, Debug, PartialEq)]
pub enum Sample {
    Value(Value),
    Anchor(Anchor),
    /// One byte per point: 0 is the `min` of the manifest, 255 its `max`.
    Bins(Vec<u8>),
}

/// "At this time the position was here, and it moves this fast." The tablet draws the rest itself.
#[derive(Clone, Debug, PartialEq)]
pub struct Anchor {
    pub pos: f64,
    pub per_sec: f64,
    /// When the sound at `pos` leaves the plugin: mach time, see [`now_ns`](crate::now_ns).
    pub at_ns: u64,
    pub running: bool,
    /// The position counts modulo this.
    pub length: Option<f64>,
    /// The fields from the manifest, an object. They hold until the next anchor.
    pub fields: Value,
    /// A change that is already certain.
    pub next: Option<Next>,
}

/// From `at_ns` on, this replaces position, time and fields.
#[derive(Clone, Debug, PartialEq)]
pub struct Next {
    pub at_ns: u64,
    pub pos: f64,
    pub fields: Value,
}

/// More than this is a new movement (contract section 7).
const TOLERANCE: f64 = 0.002;

fn seconds(from: u64, to: u64) -> f64 {
    (to as i128 - from as i128) as f64 / 1e9
}

fn fields_json(v: &Value) -> Json {
    if v.is_null() { json!({}) } else { v.to_json() }
}

impl Anchor {
    /// NaN and infinity can't be sent.
    pub(crate) fn is_finite(&self) -> bool {
        let next = self.next.as_ref().is_none_or(|n| n.pos.is_finite());
        self.pos.is_finite() && self.per_sec.is_finite() && self.length.is_none_or(|l| l.is_finite() && l > 0.0) && next
    }

    pub(crate) fn to_json(&self) -> Json {
        let mut o = json!({"pos": self.pos, "perSec": self.per_sec, "atNs": self.at_ns, "running": self.running, "fields": fields_json(&self.fields)});
        if let Some(l) = self.length {
            o["length"] = json!(l);
        }
        if let Some(n) = &self.next {
            o["next"] = json!({"atNs": n.at_ns, "pos": n.pos, "fields": fields_json(&n.fields)});
        }
        o
    }

    /// Does somebody who has only `self` still draw the right thing when `new` is true?
    pub(crate) fn predicts(&self, new: &Anchor) -> bool {
        if self.running != new.running || self.length != new.length {
            return false;
        }
        // Has the announced change happened?
        let (mut pos, mut at, mut fields, mut next) = (self.pos, self.at_ns, &self.fields, self.next.as_ref());
        if let Some(n) = next.filter(|n| n.at_ns <= new.at_ns) {
            (pos, at, fields, next) = (n.pos, n.at_ns, &n.fields, None);
        }
        let same_next = match (next, &new.next) {
            (None, None) => true,
            (Some(a), Some(b)) => a.fields == b.fields && a.pos == b.pos && seconds(a.at_ns, b.at_ns).abs() <= TOLERANCE,
            _ => false,
        };
        if fields != &new.fields || !same_next {
            return false;
        }
        if self.running {
            pos += self.per_sec * seconds(at, new.at_ns);
        }
        let mut off = (new.pos - pos).abs();
        if let Some(l) = self.length {
            off %= l;
            off = off.min(l - off);
        }
        // Standing still there is no speed to turn the distance into time.
        off <= if self.running { TOLERANCE * new.per_sec.abs().max(self.per_sec.abs()) } else { 0.0 } + 1e-9
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(ms: u64, pos: f64) -> Anchor {
        Anchor { pos, per_sec: 2.0, at_ns: ms * 1_000_000, running: true, length: Some(4.0), fields: Value::object([("pass", 0)]), next: None }
    }

    #[test]
    fn an_even_movement_needs_no_new_anchor() {
        let a = at(1000, 1.0);
        assert!(a.predicts(&at(1500, 2.0)));
        assert!(a.predicts(&at(3000, 1.0)), "once around");
        assert!(a.predicts(&at(1500, 2.0039)) && !a.predicts(&at(1500, 2.0041)), "2 ms at 2 per second are 0.004");
        assert!(at(1000, 3.999).predicts(&at(1001, 0.001)), "over the end of the loop");
        assert!(!a.predicts(&Anchor { running: false, ..at(1000, 1.0) }));
        assert!(!a.predicts(&Anchor { fields: Value::object([("pass", 1)]), ..at(1500, 2.0) }));
        assert!(!a.predicts(&Anchor { per_sec: 3.0, ..at(2000, 3.4) }));
    }

    #[test]
    fn an_announced_change_needs_no_new_anchor() {
        let next = Next { at_ns: 2_000_000_000, pos: 0.0, fields: Value::object([("pass", 1)]) };
        let a = Anchor { next: Some(next.clone()), ..at(1500, 3.0) };
        assert!(!at(1500, 3.0).predicts(&a), "announcing is news");
        assert!(a.predicts(&Anchor { next: Some(next), ..at(1600, 3.2) }));
        assert!(a.predicts(&Anchor { fields: Value::object([("pass", 1)]), ..at(2100, 0.2) }));
        assert!(!a.predicts(&at(2100, 0.2)), "it didn't happen");
        assert!(!a.predicts(&at(1600, 3.2)), "it was called off");
    }
}
