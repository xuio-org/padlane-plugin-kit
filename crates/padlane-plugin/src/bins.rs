//! Pictures of the sound: a spectrum and an oscilloscope, or any other row of points.
//!
//! The audio thread only copies samples onto a [`Tape`]. Whoever shows the picture (the connection to Padlane, the
//! window) asks for it at its own rate and calculates it on its own thread. While nobody asks, not even the samples
//! are copied.
use crate::clock::now_ns;
use crate::core::{lock, Core};
use std::f64::consts::TAU;
use std::sync::atomic::{fence, AtomicBool, AtomicU32, AtomicU64, Ordering::*};
use std::sync::{Arc, Mutex};

/// Somebody who asked within this time still looks. The slowest stream asks once a second.
const LOOKS: u64 = 2_500_000_000;
/// Without a block for this long the sound counts as silent: some hosts stop calling a plugin in silence.
const PAUSE: u64 = 250_000_000;

type Picture = Box<dyn FnMut(u64) -> Vec<u8> + Send>;

/// The newest picture of a stream of the type `bins`.
pub struct BinsCell {
    min: f64,
    max: f64,
    /// When somebody asked last; 0 = nobody looks.
    asked: AtomicU64,
    /// Calculates the picture. `None`: the plugin sets the points itself.
    picture: Mutex<Option<Picture>>,
    /// Odd while somebody writes, 0 = never written. As in [`StreamCell`](crate::core::StreamCell).
    turn: AtomicU64,
    points: Box<[AtomicU32]>,
}

impl BinsCell {
    pub(crate) fn new(len: usize, min: f64, max: f64) -> Self {
        let points = (0..len).map(|_| AtomicU32::new(0)).collect();
        BinsCell { min, max, asked: AtomicU64::new(0), picture: Mutex::default(), turn: AtomicU64::new(0), points }
    }

    fn is_wanted(&self, now: u64) -> bool {
        now.saturating_sub(self.asked.load(Relaxed)) < LOOKS
    }

    /// The stream was opened or closed.
    pub fn want(&self, on: bool) {
        self.asked.store(if on { now_ns() } else { 0 }, Relaxed);
    }

    fn write(&self, points: &[f32]) {
        let turn = self.turn.load(Relaxed);
        // Two writers at once would mix their pictures. The second one gives up; the next one comes soon.
        if turn % 2 == 1 || self.turn.compare_exchange(turn, turn + 1, AcqRel, Relaxed).is_err() {
            return;
        }
        for (i, cell) in self.points.iter().enumerate() {
            let v = points.get(i).map_or(self.min, |v| *v as f64);
            cell.store(byte(v, self.min, self.max) as u32, Release);
        }
        self.turn.store(turn + 2, Release);
    }

    /// The picture as it is now, one byte per point. Never call it on the audio thread: it calculates and may wait.
    pub fn read(&self, now: u64) -> Option<Vec<u8>> {
        self.asked.store(now, Relaxed);
        if let Some(picture) = &mut *lock(&self.picture) {
            return Some(picture(now));
        }
        for _ in 0..1000 {
            let turn = self.turn.load(Acquire);
            if turn == 0 {
                return None;
            }
            let bytes = self.points.iter().map(|p| p.load(Acquire) as u8).collect();
            if turn.is_multiple_of(2) && self.turn.load(Acquire) == turn {
                return Some(bytes);
            }
            std::hint::spin_loop();
        }
        None
    }
}

/// 0 = `min`, 255 = `max`. What isn't a number becomes 0.
fn byte(v: f64, min: f64, max: f64) -> u8 {
    ((v - min) / (max - min) * 255.0).round() as u8
}

/// A stream of the type `bins` whose points the plugin calculates itself. For the usual pictures there are
/// [`Setup::spectrum`](crate::Setup::spectrum) and [`Setup::scope`](crate::Setup::scope).
#[derive(Clone)]
pub struct Bins {
    pub(crate) core: Arc<Core>,
    pub(crate) index: usize,
}

impl Bins {
    pub(crate) fn cell(&self) -> &BinsCell {
        self.core.bins[self.index].as_ref().expect("a handle is made only for bins")
    }

    /// Does anybody look right now? If not, there is no need to calculate the points.
    pub fn is_wanted(&self) -> bool {
        self.cell().is_wanted(now_ns())
    }

    /// The points in the unit of the manifest, as many as its `len`; missing ones are `min`. From any thread, also in
    /// `process`.
    pub fn set(&self, points: &[f32]) {
        self.cell().write(points);
    }

    /// The newest picture, one byte per point: 0 = `min`, 255 = `max`. For the window, never in `process`.
    pub fn latest(&self) -> Option<Vec<u8>> {
        self.cell().read(now_ns())
    }
}

/// The last moments of the sound, both channels mixed to one.
struct Tape {
    samples: Box<[AtomicU32]>,
    /// Samples written since the start.
    head: AtomicU64,
    /// What was written before this belongs to an earlier time.
    from: AtomicU64,
    running: AtomicBool,
    /// Time of the last block.
    fed: AtomicU64,
}

impl Tape {
    /// For looking back `frames` samples, while blocks of up to `block` samples come in.
    fn new(frames: usize, block: usize) -> Arc<Self> {
        let size = (frames + 4 * block.max(1024)).next_power_of_two();
        let samples = (0..size).map(|_| AtomicU32::new(0)).collect();
        let (head, from, fed) = (AtomicU64::new(0), AtomicU64::new(0), AtomicU64::new(0));
        Arc::new(Tape { samples, head, from, running: AtomicBool::new(false), fed })
    }

    fn write(&self, left: &[f32], right: &[f32], now: u64) {
        let head = self.head.load(Relaxed);
        if !self.running.swap(true, Relaxed) {
            self.from.store(head, Relaxed);
        }
        let mask = self.samples.len() - 1;
        for (i, (l, r)) in left.iter().zip(right).enumerate() {
            self.samples[(head as usize + i) & mask].store(((l + r) * 0.5).to_bits(), Relaxed);
        }
        self.head.store(head + left.len().min(right.len()) as u64, Release);
        self.fed.store(now, Relaxed);
    }

    /// Copies the newest samples, the newest one last. Where there was no sound, it is 0.
    fn read(&self, out: &mut [f32], now: u64) {
        if now.saturating_sub(self.fed.load(Relaxed)) > PAUSE {
            return out.fill(0.0);
        }
        // The audio thread overtakes only a reader that was held up. Then a new attempt is right; and if that happens
        // again and again, one torn picture is no harm.
        for _ in 0..3 {
            let (head, from) = (self.head.load(Acquire), self.from.load(Relaxed));
            let (len, size) = (out.len() as u64, self.samples.len() as u64);
            for (i, x) in out.iter_mut().enumerate() {
                // How far back this one is.
                let back = len - i as u64;
                let there = head >= from + back;
                *x = if there { f32::from_bits(self.samples[((head - back) % size) as usize].load(Relaxed)) } else { 0.0 };
            }
            fence(Acquire);
            if self.head.load(Relaxed) - head <= (size - len) / 2 {
                return;
            }
        }
    }
}

/// Where a spectrum or an oscilloscope gets its sound from.
#[derive(Clone)]
struct Feed {
    bins: Bins,
    tape: Arc<Tape>,
}

impl Feed {
    fn feed(&self, left: &[f32], right: &[f32]) {
        let now = now_ns();
        if self.bins.cell().is_wanted(now) {
            self.tape.write(left, right, now);
        } else {
            self.tape.running.store(false, Relaxed);
        }
    }
}

macro_rules! feeds {
    ($(#[$doc:meta])* $name:ident) => {
        $(#[$doc])*
        #[derive(Clone)]
        pub struct $name(Feed);

        impl $name {
            /// Call it in `process` with every block. It only copies the samples, and only while somebody looks. The
            /// two channels are mixed; for one alone give it twice.
            pub fn feed(&self, left: &[f32], right: &[f32]) {
                self.0.feed(left, right);
            }
        }
    };
}
feeds!(/// A live spectrum. See [`Setup::spectrum`](crate::Setup::spectrum).
    Spectrum);
feeds!(/// An oscilloscope that stands still for a steady tone. See [`Setup::scope`](crate::Setup::scope).
    Scope);

/// How a spectrum looks. The number of bands and the range in dB come from the manifest.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SpectrumLook {
    /// Samples per picture: 1024, 2048, 4096 or 8192. More tells low tones apart better and follows more slowly.
    pub size: usize,
    /// Lower end of the first band in Hz.
    pub low: f64,
    /// Upper end of the last band in Hz. The bands between them are equally wide for the ear.
    pub high: f64,
    /// How fast a band falls when its tone is gone, in dB per second. It rises at once.
    pub fall: f64,
}

impl Default for SpectrumLook {
    fn default() -> Self {
        SpectrumLook { size: 4096, low: 20.0, high: 20_000.0, fall: 60.0 }
    }
}

/// How an oscilloscope looks. The number of points comes from the manifest.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ScopeLook {
    /// The time from the first to the last point, 1 to 100 ms.
    pub millis: f64,
}

impl Default for ScopeLook {
    fn default() -> Self {
        ScopeLook { millis: 20.0 }
    }
}

pub(crate) fn spectrum(bins: Bins, sample_rate: f64, max_block: usize, look: &SpectrumLook) -> Spectrum {
    let cell = bins.cell();
    let mut bands = Bands::new(cell.points.len(), sample_rate, look);
    let (min, max, fall) = (cell.min, cell.max, look.fall.max(0.0));
    let tape = Tape::new(bands.fft.size(), max_block);
    let t = tape.clone();
    let (mut sound, mut new, mut last) = (vec![0.0; bands.fft.size()], vec![0.0; cell.points.len()], 0);
    let mut shown = vec![min; new.len()];
    *lock(&cell.picture) = Some(Box::new(move |now| {
        t.read(&mut sound, now);
        bands.measure(&sound, &mut new);
        let down = fall * now.saturating_sub(last) as f64 * 1e-9;
        last = now;
        for (s, n) in shown.iter_mut().zip(&new) {
            *s = (*s - down).max(*n).max(min);
        }
        shown.iter().map(|v| byte(*v, min, max)).collect()
    }));
    Spectrum(Feed { bins, tape })
}

pub(crate) fn scope(bins: Bins, sample_rate: f64, max_block: usize, look: &ScopeLook) -> Scope {
    let cell = bins.cell();
    let (len, min, max) = (cell.points.len(), cell.min, cell.max);
    let shown = (look.millis.clamp(1.0, 100.0) * 1e-3 * sample_rate).ceil().max(2.0) as usize;
    // The start is searched in the 50 ms before: one turn of 20 Hz.
    let search = (0.05 * sample_rate) as usize;
    let tape = Tape::new(shown + search, max_block);
    let t = tape.clone();
    let mut sound = vec![0.0; shown + search];
    *lock(&cell.picture) = Some(Box::new(move |now| {
        t.read(&mut sound, now);
        let start = rising(&sound, search);
        let part = &sound[start..start + shown];
        (0..len).map(|i| byte(point(part, i, len) as f64, min, max)).collect()
    }));
    Scope(Feed { bins, tape })
}

/// The newest place up to `latest` where the sound comes up through zero. It has to have been clearly below zero
/// before, so that noise around zero doesn't count. `latest` if there is none.
fn rising(sound: &[f32], latest: usize) -> usize {
    let peak = sound.iter().fold(0f32, |m, s| m.max(s.abs()));
    let (mut below, mut found) = (false, latest);
    for (i, s) in sound[..=latest].iter().enumerate() {
        if *s < -0.1 * peak {
            below = true;
        } else if below && *s >= 0.0 {
            (below, found) = (false, i);
        }
    }
    found
}

/// Point `i` of `len` across `sound`: between two samples the line between them, and of several samples the loudest,
/// so that short peaks stay visible.
fn point(sound: &[f32], i: usize, len: usize) -> f32 {
    let step = (sound.len() - 1) as f64 / (len.max(2) - 1) as f64;
    let at = i as f64 * step;
    if step > 1.0 {
        let (a, b) = ((at - step / 2.0).max(0.0).ceil() as usize, (at + step / 2.0) as usize);
        let part = &sound[a..=b.clamp(a, sound.len() - 1)];
        return part.iter().fold(0.0, |m: f32, s| if s.abs() > m.abs() { *s } else { m });
    }
    let (a, part) = ((at as usize).min(sound.len() - 2), at.fract() as f32);
    let part = if at as usize > a { 1.0 } else { part };
    sound[a] + (sound[a + 1] - sound[a]) * part
}

/// Levels of bands that are equally wide for the ear.
struct Bands {
    fft: Fft,
    window: Vec<f32>,
    /// Lower end of every band and the upper end of the last, counted in lines of the FFT.
    edges: Vec<f64>,
    low: f64,
    /// Bands per e-fold of the frequency.
    per_e: f64,
    windowed: Vec<f32>,
    db: Vec<f64>,
}

impl Bands {
    fn new(bands: usize, sample_rate: f64, look: &SpectrumLook) -> Self {
        let size = look.size.clamp(1024, 8192).next_power_of_two();
        let line = sample_rate / size as f64;
        let low = look.low.max(1.0) / line;
        let ratio = (look.high.max(1.0) / line / low).max(1.001);
        let edges = (0..=bands).map(|b| low * ratio.powf(b as f64 / bands as f64)).collect();
        let window = (0..size).map(|i| (0.5 - 0.5 * (TAU * i as f64 / size as f64).cos()) as f32).collect();
        let (windowed, db) = (vec![0.0; size], vec![0.0; size / 2 + 1]);
        Bands { fft: Fft::new(size), window, edges, low, per_e: bands as f64 / ratio.ln(), windowed, db }
    }

    /// The level of every band in dB; a sine at full level has 0 dB.
    fn measure(&mut self, sound: &[f32], out: &mut [f64]) {
        for ((x, s), w) in self.windowed.iter_mut().zip(sound).zip(&self.window) {
            *x = s * w;
        }
        self.fft.power(&self.windowed, &mut self.db);
        let whole = 4.0 / self.fft.size() as f64;
        for d in &mut self.db {
            *d = 10.0 * (*d * whole * whole).max(1e-20).log10();
        }
        let (db, last) = (&self.db, self.db.len() - 1);
        let between = |at: f64| {
            let i = (at as usize).min(last - 1);
            db[i] + (db[i + 1] - db[i]) * (at - i as f64)
        };
        for (o, e) in out.iter_mut().zip(self.edges.windows(2)) {
            if e[0] >= last as f64 {
                *o = -200.0; // above half the sample rate
                continue;
            }
            let (a, b) = (e[0], e[1].min(last as f64));
            *o = between(a).max(between(b));
            for d in db.iter().take(b as usize + 1).skip(a.ceil() as usize) {
                *o = o.max(*d);
            }
        }
        // A tone between two lines shows up to 1.4 dB too low in both. A parabola through the three highest points
        // finds its real level and place.
        for (k, d) in db.windows(3).enumerate() {
            let (a, b, c) = (d[0], d[1], d[2]);
            if b > a && b >= c {
                let aside = 0.5 * (a - c) / (a - 2.0 * b + c);
                let band = ((k as f64 + 1.0 + aside) / self.low).ln() * self.per_e;
                if band >= 0.0 {
                    if let Some(o) = out.get_mut(band as usize) {
                        *o = o.max(b - 0.25 * (a - c) * aside);
                    }
                }
            }
        }
    }
}

/// The Fourier transform of real numbers: two of them become one complex number, so it is half as long.
struct Fft {
    /// e^(-2 pi i k / size) for k below half the size.
    turns: Vec<(f32, f32)>,
    z: Vec<(f32, f32)>,
}

impl Fft {
    /// `size` is a power of 2, at least 4.
    fn new(size: usize) -> Self {
        let turns = (0..size / 2).map(|k| -TAU * k as f64 / size as f64).map(|a| (a.cos() as f32, a.sin() as f32)).collect();
        Fft { turns, z: vec![(0.0, 0.0); size / 2] }
    }

    fn size(&self) -> usize {
        self.z.len() * 2
    }

    /// The squared size of every line, from 0 to half the sample rate.
    fn power(&mut self, x: &[f32], out: &mut [f64]) {
        let half = self.z.len();
        let shift = usize::BITS - half.trailing_zeros();
        for (i, pair) in x.chunks_exact(2).enumerate() {
            self.z[i.reverse_bits() >> shift] = (pair[0], pair[1]);
        }
        let mut len = 2;
        while len <= half {
            let step = self.size() / len;
            for block in self.z.chunks_exact_mut(len) {
                let (front, back) = block.split_at_mut(len / 2);
                for (k, (a, b)) in front.iter_mut().zip(back).enumerate() {
                    let t = times(*b, self.turns[k * step]);
                    (*a, *b) = ((a.0 + t.0, a.1 + t.1), (a.0 - t.0, a.1 - t.1));
                }
            }
            len *= 2;
        }
        // Takes the even and the odd samples apart again.
        for (k, o) in out.iter_mut().enumerate().take(half + 1) {
            let (a, b) = (self.z[k % half], self.z[(half - k) % half]);
            let even = ((a.0 + b.0) * 0.5, (a.1 - b.1) * 0.5);
            let odd = ((a.1 + b.1) * 0.5, (b.0 - a.0) * 0.5);
            let t = times(odd, if k == half { (-1.0, 0.0) } else { self.turns[k] });
            let (re, im) = ((even.0 + t.0) as f64, (even.1 + t.1) as f64);
            *o = re * re + im * im;
        }
    }
}

fn times(a: (f32, f32), b: (f32, f32)) -> (f32, f32) {
    (a.0 * b.0 - a.1 * b.1, a.0 * b.1 + a.1 * b.0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use assert_no_alloc::assert_no_alloc;
    use padlane_model::{Class, Manifest, Stream};

    const RATE: f64 = 48_000.0;

    fn sine(hz: f64, level: f64, n: usize) -> Vec<f32> {
        (0..n).map(|i| (level * (TAU * hz * i as f64 / RATE).sin()) as f32).collect()
    }

    fn noise(n: usize) -> Vec<f32> {
        let mut seed = 1u64;
        let mut next = || {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (seed >> 40) as f32 / (1 << 23) as f32 - 1.0
        };
        (0..n).map(|_| next()).collect()
    }

    fn setup() -> crate::Setup {
        let m = Manifest::new("org.example.bins", "Bins", "1.0.0", Class::Effect)
            .stream("spectrum", Stream::bins(256, -90.0, 0.0).unit("dB"))
            .stream("scope", Stream::bins(256, -1.0, 1.0))
            .stream("own", Stream::bins(4, 0.0, 10.0));
        let core = Core::new(m).unwrap();
        crate::Setup { sample_rate: RATE, max_block: 512, offline: false, reason: crate::Reason::First, core }
    }

    #[test]
    fn the_fast_transform_is_the_slow_one() {
        for size in [4, 8, 64, 1024] {
            let x = noise(size);
            let mut fast = vec![0.0; size / 2 + 1];
            Fft::new(size).power(&x, &mut fast);
            for (k, fast) in fast.iter().enumerate() {
                let (mut re, mut im) = (0.0, 0.0);
                for (i, s) in x.iter().enumerate() {
                    let a = -TAU * (k * i % size) as f64 / size as f64;
                    re += *s as f64 * a.cos();
                    im += *s as f64 * a.sin();
                }
                let slow = re * re + im * im;
                assert!((fast.sqrt() - slow.sqrt()).abs() < 1e-3, "size {size}, line {k}: {fast} and {slow}");
            }
        }
    }

    #[test]
    fn a_tone_is_in_its_band_with_its_level() {
        for size in [1024, 2048, 4096, 8192] {
            let look = SpectrumLook { size, ..Default::default() };
            let mut bands = Bands::new(256, RATE, &look);
            let mut out = vec![0.0; 256];
            // Tones on a line, between two lines and anywhere, all above the fourth line of the smallest size.
            for (hz, level) in [(375.0, 1.0), (398.4375, 0.5), (1000.0, 0.1), (3333.3, 1.0), (12_345.6, 0.01)] {
                bands.measure(&sine(hz, level, size), &mut out);
                let loudest = (0..256).max_by(|a, b| out[*a].total_cmp(&out[*b])).unwrap();
                let band = (hz / 20.0f64).log(1000.0) * 256.0;
                assert!((loudest as f64 + 0.5 - band).abs() <= 1.0, "{size}, {hz} Hz: band {loudest} instead of {band}");
                let db = 20.0 * f64::log10(level);
                assert!((out[loudest] - db).abs() < 0.5, "{size}, {hz} Hz: {} instead of {db} dB", out[loudest]);
            }
        }
    }

    #[test]
    fn a_spectrum_costs_nothing_while_nobody_looks_and_falls_smoothly() {
        let setup = setup();
        let spectrum = setup.spectrum("spectrum", &SpectrumLook::default());
        let cell = spectrum.0.bins.cell();
        let tone = sine(1000.0, 1.0, 512 * 20);
        let play = |sound: &[f32]| assert_no_alloc(|| sound.chunks(512).for_each(|b| spectrum.feed(b, b)));
        play(&tone);
        assert_eq!(spectrum.0.tape.head.load(Relaxed), 0, "nobody looks, nothing is copied");
        let now = now_ns();
        assert_eq!(cell.read(now), Some(vec![0; 256]), "the first picture is silence");
        play(&tone);
        assert_eq!(spectrum.0.tape.head.load(Relaxed), 512 * 20);
        let loudest = |b: Option<Vec<u8>>| *b.unwrap().iter().max().unwrap();
        assert_eq!(loudest(cell.read(now)), 255);
        play(&[0.0; 512 * 20]);
        // 60 dB per second of 90 dB: 34 of 255 in 0.2 s.
        assert!(loudest(cell.read(now + 200_000_000)).abs_diff(221) <= 1);
        cell.want(false);
        play(&tone);
        assert_eq!(spectrum.0.tape.head.load(Relaxed), 512 * 40);
        // What comes after a break isn't mixed with what was before it.
        cell.want(true);
        play(&[0.5; 512]);
        let mut last = [0.0; 1024];
        spectrum.0.tape.read(&mut last, now_ns());
        assert_eq!((last[511], last[512]), (0.0, 0.5));
        spectrum.0.tape.read(&mut last, now_ns() + 2 * PAUSE);
        assert_eq!(last, [0.0; 1024], "no blocks any more is silence");
    }

    #[test]
    fn an_oscilloscope_starts_at_the_same_place_of_the_wave() {
        let setup = setup();
        let scope = setup.scope("scope", &ScopeLook::default());
        let cell = scope.0.bins.cell();
        assert_eq!(cell.read(now_ns()), Some(vec![128; 256]));
        // 100 Hz: two turns in 20 ms. The blocks don't fit into the turns.
        let tone = sine(100.0, 0.8, 512 * 200);
        for (i, b) in tone.chunks(512).enumerate() {
            scope.feed(b, b);
            if i > 20 {
                let p = cell.read(now_ns()).unwrap();
                assert!(p[0].abs_diff(128) <= 4, "block {i} starts at {}", p[0]);
                assert!(p[32].abs_diff(230) <= 2 && p[95].abs_diff(26) <= 2 && p[159].abs_diff(230) <= 2, "block {i}: {p:?}");
            }
        }
    }

    #[test]
    fn a_short_picture_has_the_peaks_and_a_long_one_the_lines_between() {
        let mut sound = [0.0; 100];
        sound[50] = -1.0;
        assert_eq!((0..10).map(|i| point(&sound, i, 10)).filter(|p| *p == -1.0).count(), 1);
        assert_eq!((0..5).map(|i| point(&[0.0, 1.0, 0.0], i, 5)).collect::<Vec<_>>(), [0.0, 0.5, 1.0, 0.5, 0.0]);
        assert_eq!(point(&[0.5, 1.0], 0, 1), 0.5);
    }

    #[test]
    fn own_points_arrive_as_bytes() {
        let own = setup().bins("own");
        assert!(!own.is_wanted());
        assert_eq!(own.latest(), None);
        assert!(own.is_wanted());
        assert_no_alloc(|| own.set(&[0.0, 10.0, f32::NAN]));
        assert_eq!(own.latest(), Some(vec![0, 255, 0, 0]));
        own.set(&[-1.0, 5.0, 99.0, 2.0, 1.0]);
        assert_eq!(own.latest(), Some(vec![0, 128, 255, 51]));
    }

    /// Not a limit, only a number to know: `cargo test --release -p padlane-plugin how_long -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn how_long_a_picture_takes() {
        let setup = setup();
        for size in [1024, 2048, 4096, 8192] {
            let spectrum = setup.spectrum("spectrum", &SpectrumLook { size, ..Default::default() });
            let cell = spectrum.0.bins.cell();
            cell.want(true);
            let sound = noise(512);
            (0..40).for_each(|_| spectrum.feed(&sound, &sound));
            let start = std::time::Instant::now();
            (0..1000).for_each(|_| drop(cell.read(now_ns())));
            println!("spectrum of {size}: {:.1} us", start.elapsed().as_secs_f64() * 1e3);
            let start = std::time::Instant::now();
            (0..1000).for_each(|_| spectrum.feed(&sound, &sound));
            println!("  a block of 512 samples: {:.2} us", start.elapsed().as_secs_f64() * 1e3);
        }
    }
}
