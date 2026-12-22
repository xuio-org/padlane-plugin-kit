//! The host's transport: tempo, position, and the exact sample of every grid line.
//!
//! Everything is calculated from the song position of the current block, so rounding errors don't add up.
//! Every line is reported exactly once, also when it falls between two blocks.

/// Lines this close (in samples) to a sample count as being on it. It hides rounding in the host's numbers.
const EPS: f64 = 1e-3;
/// Less than this, in beats, is a host that corrects its position and not somebody who jumps back.
const BACK: f64 = 1.0;

/// What the host says at the start of a block.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct HostTime {
    pub playing: bool,
    /// Beats (quarter notes) per minute.
    pub tempo: f64,
    /// Song position in beats.
    pub beats: f64,
    /// Song position of the last bar line, if the host tells.
    pub bar_start: Option<f64>,
    /// Time signature, for example (6, 8).
    pub signature: (u32, u32),
    /// Start and end of the loop in beats, while looping is on.
    pub cycle: Option<(f64, f64)>,
}

impl Default for HostTime {
    fn default() -> Self {
        HostTime { playing: false, tempo: 120.0, beats: 0.0, bar_start: None, signature: (4, 4), cycle: None }
    }
}

/// What happened to the song position in this block.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Change {
    /// It went on normally (or stood still).
    #[default]
    None,
    /// The loop jumped back to its start.
    LoopWrap,
    /// Somebody moved the position.
    Seek,
    /// Playing began.
    Start,
    /// Playing ended.
    Stop,
}

/// Which lines [`Transport::crossings`] looks for.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Grid {
    unit: Unit,
    swing: f64,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Unit {
    Beats(f64),
    PerBar(u32),
}

impl Grid {
    /// Every bar line.
    pub fn bar() -> Grid {
        Grid::steps(1)
    }
    /// `n` equal steps in every bar, counted from the bar line.
    pub fn steps(n: u32) -> Grid {
        Grid { unit: Unit::PerBar(n), swing: 0.0 }
    }
    /// A line every `beats` quarter notes, counted from the start of the song. 0.25 = sixteenth notes.
    pub fn beats(beats: f64) -> Grid {
        Grid { unit: Unit::Beats(beats), swing: 0.0 }
    }
    /// Delays every second step. 0 = straight, 0.67 = triplets, 1 = half a step late.
    /// Change it on a bar line: in the middle of a delayed step that step could be missed or come twice.
    pub fn swing(self, amount: f64) -> Grid {
        Grid { swing: swing_offset(1, amount), ..self }
    }
}

/// How late step number `step` is, in steps, for a swing `amount` of 0 to 1.
pub fn swing_offset(step: i64, amount: f64) -> f64 {
    if step.rem_euclid(2) == 1 { amount.clamp(0.0, 1.0) * 0.5 } else { 0.0 }
}

/// A grid line inside the block.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Crossing {
    /// The first sample at or after the line.
    pub sample: usize,
    /// Number of the line: from the bar line for [`Grid::steps`], from the start of the song for [`Grid::beats`].
    pub step: i64,
    /// Song position of the line in beats, with swing.
    pub beats: f64,
}

/// A part of the block in which the position moves on without a jump. A loop end inside a block makes two.
#[derive(Clone, Copy, Debug, Default)]
struct Span {
    /// First sample and number of samples.
    from: usize,
    len: usize,
    /// Song position at `from`.
    beats: f64,
    /// Lines after `lo` and up to `hi` belong to this part. The next block starts with this `hi` as its `lo`:
    /// so no line is lost between two blocks and none comes twice.
    lo: f64,
    hi: f64,
    bar_start: f64,
}

/// The transport in the current block.
#[derive(Clone, Debug)]
pub struct Transport {
    pub playing: bool,
    /// Beats (quarter notes) per minute.
    pub tempo: f64,
    /// Song position at the first sample, in beats.
    pub beats: f64,
    /// Song position of the last bar line at the first sample.
    pub bar_start: f64,
    /// Time signature, for example (6, 8).
    pub signature: (u32, u32),
    /// What happened, and at which sample.
    pub change: Change,
    pub change_sample: usize,
    per_sample: f64,
    spans: [Span; 2],
    /// Where the next block should start, while playing.
    expected: f64,
    /// The next block starts with the jump of the loop.
    wrap_next: bool,
    /// The loop, while the position is on its way to its end.
    cycle: Option<(f64, f64)>,
    /// By how many beats the loop jumped back at the first sample, and at the start of the second span. 0 = it didn't.
    jumped: [f64; 2],
    /// Playing began here, or somebody moved the position back by more than [`BACK`].
    started_over: bool,
}

impl Default for Transport {
    fn default() -> Self {
        Transport {
            playing: false,
            tempo: 120.0,
            beats: 0.0,
            bar_start: 0.0,
            signature: (4, 4),
            change: Change::None,
            change_sample: 0,
            per_sample: 0.0,
            spans: [Span::default(); 2],
            expected: 0.0,
            wrap_next: false,
            cycle: None,
            jumped: [0.0; 2],
            started_over: false,
        }
    }
}

impl Transport {
    /// Goes to the next block. The shell calls this before `process`.
    pub fn next_block(&mut self, host: &HostTime, frames: usize, sample_rate: f64) {
        let was = (self.playing, self.beats, self.expected, self.wrap_next);
        let last_hi = self.last_hi();
        let tempo = if host.tempo > 0.0 { host.tempo } else { self.tempo };
        let per_sample = tempo / 60.0 / sample_rate.max(1.0);
        // The tempo may move inside a block, so the position is never exactly as expected.
        let near = |a: f64, b: f64| (a - b).abs() < per_sample * (2.0 + 0.05 * frames as f64);
        let cycle = host.cycle.filter(|(from, to)| to > from);
        let mut beats = host.beats;

        self.change = Change::None;
        self.change_sample = 0;
        let mut goes_on = false;
        match (was.0, host.playing) {
            (false, true) => self.change = Change::Start,
            (true, false) => self.change = Change::Stop,
            (false, false) if beats != was.1 => self.change = Change::Seek,
            (false, false) => {}
            (true, true) => {
                if let (true, Some((from, to))) = (was.3, cycle) {
                    // Some hosts name the loop end here, others its start. It is the same moment.
                    if near(beats, to) {
                        beats += from - to;
                    }
                }
                if near(beats, was.2) {
                    goes_on = !was.3;
                    self.change = if was.3 { Change::LoopWrap } else { Change::None };
                } else {
                    let to_loop = cycle.is_some_and(|(from, _)| beats < was.2 && near(beats, from));
                    self.change = if to_loop { Change::LoopWrap } else { Change::Seek };
                }
            }
        }

        // The end of the loop before this block, unless the host tells of no loop any more.
        let length = cycle.or(self.cycle).map_or(0.0, |(from, to)| to - from);
        self.jumped = [if self.change == Change::LoopWrap { length } else { 0.0 }, 0.0];
        self.started_over = self.change == Change::Start || (self.change == Change::Seek && beats < was.2 - BACK);
        self.cycle = None;
        self.playing = host.playing;
        self.tempo = tempo;
        self.beats = beats;
        self.signature = (host.signature.0.max(1), host.signature.1.max(1));
        self.per_sample = per_sample;
        self.bar_start = self.bar_line(host.bar_start.unwrap_or(0.0), beats);
        self.wrap_next = false;
        let lo = if goes_on { last_hi } else { beats - (1.0 - EPS) * per_sample };
        self.spans = [self.span(0, frames, beats, lo), Span::default()];
        self.expected = beats + frames as f64 * per_sample;

        let Some((from, to)) = cycle.filter(|(_, to)| host.playing && beats < to - EPS * per_sample) else { return };
        self.cycle = Some((from, to));
        if self.expected < to - EPS * per_sample {
            return;
        }
        // The loop ends in this block or right after it. A line on the loop end is the one on its start.
        let first = ((to - beats) / per_sample - EPS).ceil().max(0.0) as usize;
        self.spans[0].len = first.min(frames);
        self.spans[0].hi = self.spans[0].hi.min(to - EPS * per_sample);
        self.expected += from - to;
        if first >= frames {
            self.wrap_next = true;
            return;
        }
        let start = beats + first as f64 * per_sample + from - to;
        self.spans[1] = self.span(first, frames - first, start, from - EPS * per_sample);
        self.jumped[1] = to - from;
        if self.change == Change::None {
            self.change = Change::LoopWrap;
            self.change_sample = first;
        }
    }

    fn span(&self, from: usize, len: usize, beats: f64, lo: f64) -> Span {
        let hi = beats + (len as f64 - 1.0 + EPS) * self.per_sample;
        Span { from, len, beats, lo, hi: hi.max(lo), bar_start: self.bar_line(self.bar_start, beats) }
    }

    fn last_hi(&self) -> f64 {
        if self.spans[1].len > 0 { self.spans[1].hi } else { self.spans[0].hi }
    }

    /// The last bar line at or before `beats`, when `known` is a bar line.
    fn bar_line(&self, known: f64, beats: f64) -> f64 {
        let bar = self.bar_beats();
        known + ((beats - known) / bar + 1e-9).floor() * bar
    }

    /// Length of a bar in beats (quarter notes): 4 in 4/4, 3 in 6/8.
    pub fn bar_beats(&self) -> f64 {
        self.signature.0 as f64 * 4.0 / self.signature.1 as f64
    }

    /// Beats per sample.
    pub fn beats_per_sample(&self) -> f64 {
        self.per_sample
    }

    /// Song position at a sample of this block, also after a jump of the loop.
    pub fn beats_at(&self, sample: usize) -> f64 {
        if !self.playing {
            return self.beats;
        }
        let s = &self.spans[(self.spans[1].len > 0 && sample >= self.spans[1].from) as usize];
        s.beats + (sample - s.from) as f64 * self.per_sample
    }

    /// Where the next block begins if nothing jumps.
    pub(crate) fn next_beats(&self) -> f64 {
        if self.playing { self.expected } else { self.beats }
    }

    /// How to look for a position that was just asked for. In a loop, one past its end is the same place counted on
    /// from its start, the next time the song gets there.
    pub(crate) fn place(&self, beat: f64) -> f64 {
        let Some((from, to)) = self.cycle.filter(|(from, to)| self.playing && self.beats >= *from && beat >= *to) else { return beat };
        let inside = from + (beat - to).rem_euclid(to - from);
        if inside > self.beats - EPS * self.per_sample { inside } else { inside + to - from }
    }

    /// The same place after the jumps of the loop at the start of this block, or (`end`) inside it.
    pub(crate) fn after_jump(&self, beat: f64, end: bool) -> f64 {
        beat - self.jumped[end as usize]
    }

    /// Would a position that somebody waits for be further away now than when they began to wait?
    pub(crate) fn started_over(&self) -> bool {
        self.started_over
    }

    /// The first sample at or after a position, if it is in this block. 0 if it has passed already or the song stands
    /// still.
    pub(crate) fn sample_of(&self, beat: f64) -> Option<usize> {
        if !self.playing {
            return Some(0);
        }
        let at = |s: &Span, beat: f64| {
            let sample = ((beat - s.beats) / self.per_sample - EPS).ceil().max(0.0) as usize;
            (s.len > 0 && beat <= s.hi).then(|| s.from + sample.min(s.len - 1))
        };
        at(&self.spans[0], beat).or_else(|| at(&self.spans[1], self.after_jump(beat, true)))
    }

    /// Every line of the grid in this block, in order. Nothing while the transport stands still.
    pub fn crossings(&self, grid: Grid) -> impl Iterator<Item = Crossing> + '_ {
        // A grid without width has no lines.
        let has_lines = !matches!(grid.unit, Unit::Beats(b) if b.is_nan() || b <= 0.0);
        let spans = if self.playing && has_lines { &self.spans[..] } else { &[] };
        spans.iter().filter(|s| s.len > 0).flat_map(move |s| {
            let (origin, width, per_bar) = match grid.unit {
                Unit::Beats(b) => (0.0, b, None),
                Unit::PerBar(n) => (s.bar_start, self.bar_beats() / n.max(1) as f64, Some(n.max(1) as i64)),
            };
            // One step earlier, because swing may move a line into this block.
            let first = ((s.lo - origin) / width).floor() as i64 - 1;
            (first..)
                .map(move |i| {
                    let step = per_bar.map_or(i, |n| i.rem_euclid(n));
                    let late = if step.rem_euclid(2) == 1 { grid.swing } else { 0.0 };
                    (step, origin + (i as f64 + late) * width)
                })
                .skip_while(|(_, at)| *at <= s.lo)
                .take_while(|(_, at)| *at <= s.hi)
                .map(|(step, beats)| {
                    let sample = ((beats - s.beats) / self.per_sample - EPS).ceil().clamp(0.0, s.len as f64 - 1.0);
                    Crossing { sample: s.from + sample as usize, step, beats }
                })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A host with a sample counter: position = samples * tempo, wrapped at the loop like Live's.
    fn play(tempo: f64, sr: f64, blocks: &[usize], start: f64, cycle: Option<(f64, f64)>, grid: Grid, total: u64) -> Vec<(u64, i64)> {
        let (mut t, mut at, mut out, mut i) = (Transport::default(), 0u64, vec![], 0);
        while at < total {
            let frames = blocks[i % blocks.len()];
            i += 1;
            let mut beats = start + at as f64 * tempo / 60.0 / sr;
            if let Some((from, to)) = cycle {
                if beats >= to {
                    beats = from + (beats - from) % (to - from);
                }
            }
            let host = HostTime { playing: true, tempo, beats, cycle, ..Default::default() };
            t.next_block(&host, frames, sr);
            assert!(i == 1 || t.change == Change::None || t.change == Change::LoopWrap, "{:?} at {at}", t.change);
            out.extend(t.crossings(grid).map(|c| (at + c.sample as u64, c.step)));
            at += frames as u64;
        }
        out.retain(|c| c.0 < total);
        out
    }

    #[test]
    fn every_line_once_on_the_exact_sample_for_an_hour() {
        for (tempo, sr) in [(120.0, 48_000.0), (174.3, 44_100.0), (93.7, 96_000.0)] {
            let total = (3600.0 * sr) as u64;
            let got = play(tempo, sr, &[512, 64, 333, 1024], 0.0, None, Grid::steps(16), total);
            let per_line = 0.25 * 60.0 * sr / tempo;
            assert_eq!(got.len(), ((total - 1) as f64 / per_line) as usize + 1);
            for (i, c) in got.iter().enumerate() {
                assert_eq!(*c, ((i as f64 * per_line - EPS).ceil() as u64, i as i64 % 16), "{tempo} {sr} line {i}");
            }
        }
    }

    #[test]
    fn a_loop_restarts_the_grid_inside_a_block() {
        // One bar at 125 bpm is 92160 samples at 48 kHz, which 500 doesn't divide.
        for blocks in [&[500usize][..], &[512], &[92160 / 8]] {
            let got = play(125.0, 48_000.0, blocks, 8.0, Some((8.0, 12.0)), Grid::steps(4), 92160 * 20);
            let want: Vec<_> = (0..80).map(|i| (i * 23040, i as i64 % 4)).collect();
            assert_eq!(got, want, "{blocks:?}");
        }
        // Uneven length: the loop is one and a half bars.
        let got = play(120.0, 48_000.0, &[777], 4.0, Some((4.0, 10.0)), Grid::bar(), 144_000 * 2);
        assert_eq!(got.iter().map(|c| c.0).collect::<Vec<_>>(), [0, 96_000, 144_000, 240_000]);
    }

    #[test]
    fn swing_delays_every_second_step() {
        let got = play(120.0, 48_000.0, &[512], 0.0, None, Grid::steps(16).swing(0.5), 48_000);
        let want: Vec<_> = (0..8).map(|i| (i * 6000 + (i % 2) * 1500, i as i64)).collect();
        assert_eq!(got, want);
        assert_eq!((swing_offset(2, 1.0), swing_offset(3, 1.0), swing_offset(-1, 0.5)), (0.0, 0.5, 0.25));
    }

    #[test]
    fn changes_are_told_apart() {
        let mut t = Transport::default();
        let h = |playing, beats| HostTime { playing, beats, cycle: Some((4.0, 8.0)), ..Default::default() };
        let mut go = |playing, beats| {
            t.next_block(&h(playing, beats), 480, 48_000.0); // 0.02 beats
            (t.change, t.change_sample, t.crossings(Grid::beats(1.0)).map(|c| c.sample).collect::<Vec<_>>())
        };
        assert_eq!(go(false, 0.0), (Change::None, 0, vec![]));
        assert_eq!(go(false, 1.0), (Change::Seek, 0, vec![]));
        assert_eq!(go(true, 1.0), (Change::Start, 0, vec![0]));
        assert_eq!(go(true, 1.02), (Change::None, 0, vec![]));
        assert_eq!(go(true, 7.98), (Change::Seek, 0, vec![]), "the loop ends exactly with this block");
        assert_eq!(go(true, 4.0), (Change::LoopWrap, 0, vec![0]));
        assert_eq!(go(true, 7.99), (Change::Seek, 0, vec![240]));
        assert_eq!(go(true, 4.01), (Change::None, 0, vec![]), "the jump was in the block before");
        assert_eq!(go(true, 5.5), (Change::Seek, 0, vec![]));
        assert_eq!(go(true, 4.0), (Change::LoopWrap, 0, vec![0]), "a host that jumps early");
        assert_eq!(go(false, 4.02), (Change::Stop, 0, vec![]));
        assert_eq!(go(true, 8.0), (Change::Start, 0, vec![0]), "from behind the loop it goes on");
        assert_eq!(go(true, 8.02), (Change::None, 0, vec![]));
    }

    #[test]
    fn bars_follow_the_signature() {
        let mut t = Transport::default();
        let host = HostTime { playing: true, beats: 6.5, bar_start: Some(5.0), signature: (6, 8), tempo: 60.0, ..Default::default() };
        t.next_block(&host, 200, 100.0); // 2 beats
        assert_eq!((t.bar_start, t.bar_beats(), t.beats_at(100)), (5.0, 3.0, 7.5));
        let got: Vec<_> = t.crossings(Grid::steps(6)).map(|c| (c.sample, c.step)).collect();
        assert_eq!(got, [(0, 3), (50, 4), (100, 5), (150, 0)]);
        assert_eq!(t.crossings(Grid::beats(0.0)).count(), 0);
    }
}
