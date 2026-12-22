use serde_json::Value as Json;
use std::collections::VecDeque;

/// Most bytes that wait before something is left out.
pub const FULL: usize = 1 << 20;
/// With this much waiting the Host is stuck: close and start again.
pub const STUCK: usize = 8 << 20;
/// Longest line to the Host.
pub const MAX_LINE: usize = 4 << 20;

/// What a line is, for the order in which lines are left out. The number says which instance.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Kind {
    /// Answers, hello, info: never left out.
    Must,
    Delta(u64),
    /// Events and logs.
    Event(u64),
    Stream(u64, String),
}

/// Lines that wait to be written.
#[derive(Default)]
pub struct Outbox {
    lines: VecDeque<(Kind, Vec<u8>)>,
    bytes: usize,
    /// How much of the first line is written already. Such a line must be finished.
    written: usize,
    /// Events left out, by instance.
    pub lost: Vec<u64>,
    /// A stream was left out for good: its newest value has to be sent again later.
    pub lost_stream: bool,
}

impl Outbox {
    /// False if the line is too long; then nothing is sent.
    pub fn push(&mut self, kind: Kind, msg: &Json) -> bool {
        self.push_line(kind, msg.to_string())
    }

    /// The same for a message that is JSON already.
    pub fn push_line(&mut self, kind: Kind, msg: String) -> bool {
        let mut line = msg.into_bytes();
        line.push(b'\n');
        if line.len() > MAX_LINE {
            return false;
        }
        if matches!(kind, Kind::Stream(..)) {
            self.remove(|k| *k == kind); // only the newest counts
        }
        self.bytes += line.len();
        self.lines.push_back((kind, line));
        if self.bytes > FULL {
            self.lost_stream |= self.remove(|k| matches!(k, Kind::Stream(..)));
        }
        while self.bytes > FULL {
            let first = usize::from(self.written > 0);
            let Some(i) = (first..self.lines.len()).find(|i| matches!(self.lines[*i].0, Kind::Event(_))) else { break };
            if let Some((Kind::Event(who), line)) = self.lines.remove(i) {
                self.bytes -= line.len();
                self.lost.push(who);
            }
        }
        true
    }

    fn remove(&mut self, which: impl Fn(&Kind) -> bool) -> bool {
        let before = self.lines.len();
        let (mut first, bytes) = (self.written > 0, &mut self.bytes);
        self.lines.retain(|(k, line)| {
            let keep = std::mem::take(&mut first) || !which(k);
            if !keep {
                *bytes -= line.len();
            }
            keep
        });
        self.lines.len() < before
    }

    pub fn has_delta(&self, who: u64) -> bool {
        self.lines.iter().any(|(k, _)| *k == Kind::Delta(who))
    }

    pub fn is_stuck(&self) -> bool {
        self.bytes > STUCK
    }

    /// The next bytes to write.
    pub fn next(&self) -> Option<&[u8]> {
        self.lines.front().map(|(_, line)| &line[self.written..])
    }

    pub fn wrote(&mut self, n: usize) {
        self.written += n;
        if self.lines.front().is_some_and(|(_, line)| self.written >= line.len()) {
            self.bytes -= self.written;
            self.written = 0;
            self.lines.pop_front();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// A message of about `kb` kilobytes.
    fn msg(name: &str, kb: usize) -> Json {
        json!({"name": name, "fill": "x".repeat(kb * 1024)})
    }

    fn stream(name: &str) -> Kind {
        Kind::Stream(1, name.into())
    }

    /// Writes everything in pieces of `piece` bytes and gives the names in order.
    fn drain(o: &mut Outbox, piece: usize) -> Vec<String> {
        let mut all = Vec::new();
        while let Some(bytes) = o.next() {
            let n = bytes.len().min(piece);
            all.extend_from_slice(&bytes[..n]);
            o.wrote(n);
        }
        assert_eq!((o.bytes, o.written), (0, 0));
        let lines = String::from_utf8(all).unwrap();
        lines.lines().map(|l| serde_json::from_str::<Json>(l).unwrap()["name"].as_str().unwrap().to_string()).collect()
    }

    #[test]
    fn lines_go_out_in_order_and_whole() {
        let mut o = Outbox::default();
        for name in ["a", "b", "c"] {
            assert!(o.push(Kind::Must, &msg(name, 1)));
        }
        assert_eq!(drain(&mut o, 100), ["a", "b", "c"]);
        assert!(!o.push(Kind::Must, &msg("long", 4096)), "too long for one line");
        assert!(o.next().is_none());
    }

    #[test]
    fn only_the_newest_value_of_a_stream_waits() {
        let mut o = Outbox::default();
        o.push(stream("level"), &msg("level 1", 0));
        o.push(stream("other"), &msg("other 1", 0));
        o.push(stream("level"), &msg("level 2", 0));
        o.wrote(3); // "other 1" is on its way now and can't be taken back
        o.push(stream("other"), &msg("other 2", 0));
        o.push(Kind::Stream(2, "level".into()), &msg("level of 2", 0));
        assert!(!o.lost_stream, "replaced is not lost");
        o.written = 0;
        assert_eq!(drain(&mut o, 7), ["other 1", "level 2", "other 2", "level of 2"]);
    }

    #[test]
    fn streams_go_first_then_the_oldest_events_never_answers() {
        let mut o = Outbox::default();
        o.push(Kind::Event(1), &msg("event 1", 300));
        o.wrote(5); // half written lines stay
        o.push(stream("level"), &msg("level", 100));
        o.push(Kind::Event(2), &msg("event 2", 300));
        o.push(Kind::Delta(1), &msg("delta", 200));
        assert!(!o.lost_stream && o.lost.is_empty() && o.has_delta(1) && !o.has_delta(2));
        o.push(Kind::Must, &msg("answer 1", 200));
        assert!(o.lost_stream && o.lost.is_empty());
        o.push(Kind::Must, &msg("answer 2", 400));
        assert_eq!(o.lost, [2]);
        o.push(Kind::Must, &msg("more", 3500));
        o.push(Kind::Must, &msg("more", 3500));
        assert!(!o.is_stuck());
        o.push(Kind::Must, &msg("more", 200));
        assert!(o.is_stuck());
        o.written = 0;
        assert_eq!(drain(&mut o, 1 << 16), ["event 1", "delta", "answer 1", "answer 2", "more", "more", "more"]);
    }
}
