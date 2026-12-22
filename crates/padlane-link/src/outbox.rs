use serde_json::Value as Json;
use std::collections::VecDeque;

/// Most bytes that wait before something is left out.
pub const FULL: usize = 1 << 20;
/// With this much waiting the Host is stuck: close and start again.
pub const STUCK: usize = 2 << 20;
/// Longest line to the Host.
pub const MAX_LINE: usize = 512 * 1024;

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
}

impl Outbox {
    /// False if the line is too long; then nothing is sent.
    pub fn push(&mut self, kind: Kind, msg: &Json) -> bool {
        let mut line = msg.to_string().into_bytes();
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
            self.remove(|k| matches!(k, Kind::Stream(..)));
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

    fn remove(&mut self, which: impl Fn(&Kind) -> bool) {
        let (mut first, bytes) = (self.written > 0, &mut self.bytes);
        self.lines.retain(|(k, line)| {
            let keep = std::mem::take(&mut first) || !which(k);
            if !keep {
                *bytes -= line.len();
            }
            keep
        });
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
