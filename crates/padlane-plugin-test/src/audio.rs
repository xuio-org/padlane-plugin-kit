//! Audio in memory: WAV files, test signals, the null test and the onset finder.

use std::path::Path;

use crate::{err, Result};

/// Sound in memory, one vector per channel.
#[derive(Debug, Clone, PartialEq)]
pub struct Audio {
    /// Samples per second.
    pub sample_rate: f64,
    /// The channels; all have the same length.
    pub channels: Vec<Vec<f32>>,
}

/// Test signals for [`Audio::signal`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Signal {
    /// Zeros.
    Silence,
    /// White noise at half level, the same for every run.
    Noise,
    /// Numbers so small that a processor may get slow on them.
    Denormals,
    /// Noise in which every seventh sample is "not a number".
    NaN,
    /// Noise in which every seventh sample is plus or minus infinity.
    Infinity,
}

/// A small random generator: the same seed always gives the same numbers.
#[derive(Debug, Clone)]
pub struct Random(u64);

impl Random {
    /// A generator that starts from `seed`.
    pub fn new(seed: u64) -> Self {
        Random(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1)
    }
    /// The next number from 0 (included) to 1 (excluded).
    pub fn unit(&mut self) -> f64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 11) as f64 / (1u64 << 53) as f64
    }
    /// A whole number below `n`.
    pub fn below(&mut self, n: usize) -> usize {
        (self.unit() * n as f64) as usize
    }
}

impl Audio {
    /// Stereo silence.
    pub fn silence(sample_rate: f64, frames: usize) -> Self {
        Audio { sample_rate, channels: vec![vec![0.0; frames]; 2] }
    }

    /// A stereo test signal.
    pub fn signal(kind: Signal, sample_rate: f64, frames: usize) -> Self {
        let mut rng = Random::new(1);
        let mut a = Audio::silence(sample_rate, frames);
        for ch in &mut a.channels {
            for (i, x) in ch.iter_mut().enumerate() {
                let noise = (rng.unit() - 0.5) as f32;
                *x = match kind {
                    Signal::Silence => 0.0,
                    Signal::Noise => noise,
                    Signal::Denormals => noise * 1e-39,
                    Signal::NaN if i % 7 == 0 => f32::NAN,
                    Signal::Infinity if i % 14 == 0 => f32::INFINITY,
                    Signal::Infinity if i % 14 == 7 => f32::NEG_INFINITY,
                    _ => noise,
                };
            }
        }
        a
    }

    /// Number of samples per channel.
    pub fn frames(&self) -> usize {
        self.channels.first().map_or(0, Vec::len)
    }

    /// Length in seconds.
    pub fn seconds(&self) -> f64 {
        self.frames() as f64 / self.sample_rate
    }

    /// Reads a WAV file: 16, 24 or 32 bit whole numbers, or 32 bit float.
    pub fn read(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        let bad = |e: hound::Error| err(format!("Can't read {}: {e}.", path.display()));
        let mut r = hound::WavReader::open(path).map_err(bad)?;
        let spec = r.spec();
        let flat: Vec<f32> = match spec.sample_format {
            hound::SampleFormat::Float => r.samples::<f32>().collect::<std::result::Result<_, _>>().map_err(bad)?,
            hound::SampleFormat::Int => {
                let scale = 1.0 / (1i64 << (spec.bits_per_sample - 1)) as f32;
                r.samples::<i32>().map(|s| s.map(|v| v as f32 * scale)).collect::<std::result::Result<_, _>>().map_err(bad)?
            }
        };
        let n = spec.channels as usize;
        let channels = (0..n).map(|c| flat.iter().skip(c).step_by(n).copied().collect()).collect();
        Ok(Audio { sample_rate: spec.sample_rate as f64, channels })
    }

    /// Writes a 32 bit float WAV file, so that nothing is lost.
    pub fn write(&self, path: impl AsRef<Path>) -> Result<()> {
        let path = path.as_ref();
        let bad = |e: hound::Error| err(format!("Can't write {}: {e}.", path.display()));
        let spec = hound::WavSpec {
            channels: self.channels.len() as u16,
            sample_rate: self.sample_rate as u32,
            bits_per_sample: 32,
            sample_format: hound::SampleFormat::Float,
        };
        let mut w = hound::WavWriter::create(path, spec).map_err(bad)?;
        for i in 0..self.frames() {
            for ch in &self.channels {
                w.write_sample(ch[i]).map_err(bad)?;
            }
        }
        w.finalize().map_err(bad)
    }

    /// The same sound at another sample rate (windowed sinc, 32 samples to each side).
    pub fn resampled(&self, sample_rate: f64) -> Self {
        if sample_rate == self.sample_rate {
            return self.clone();
        }
        const HALF: isize = 32;
        let step = self.sample_rate / sample_rate;
        // Going down, everything above the new half rate has to go, or it would fold back.
        let cut = (1.0 / step).min(1.0);
        let reach = (HALF as f64 / cut).ceil() as isize;
        let frames = (self.frames() as f64 / step).round() as usize;
        let channel = |x: &Vec<f32>| -> Vec<f32> {
            (0..frames)
                .map(|i| {
                    let at = i as f64 * step;
                    let mid = at.floor() as isize;
                    let sum: f64 = (mid - reach + 1..=mid + reach)
                        .filter(|k| (0..x.len() as isize).contains(k))
                        .map(|k| {
                            let d = at - k as f64;
                            let t = std::f64::consts::PI * d * cut;
                            let sinc = if t.abs() < 1e-9 { 1.0 } else { t.sin() / t };
                            let window = 0.5 + 0.5 * (std::f64::consts::PI * d / (reach + 1) as f64).cos();
                            x[k as usize] as f64 * sinc * window * cut
                        })
                        .sum();
                    sum as f32
                })
                .collect()
        };
        Audio { sample_rate, channels: self.channels.iter().map(channel).collect() }
    }

    /// The loudest sample.
    pub fn peak(&self) -> f32 {
        self.channels.iter().flatten().fold(0.0, |m, x| m.max(x.abs()))
    }

    /// The first sample that is NaN or infinite, as (sample, channel).
    pub fn first_not_finite(&self) -> Option<(usize, usize)> {
        let first = |(c, ch): (usize, &Vec<f32>)| ch.iter().position(|x| !x.is_finite()).map(|i| (i, c));
        self.channels.iter().enumerate().filter_map(first).min()
    }
}

/// One place where two sounds differ.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Difference {
    /// Sample position.
    pub sample: usize,
    /// The same position in seconds.
    pub seconds: f64,
    /// Channel, from 0.
    pub channel: usize,
    /// The distance between the two samples.
    pub size: f32,
}

/// The result of [`null_test`].
#[derive(Debug, Clone, PartialEq)]
pub struct Null {
    /// The first sample that is further apart than the tolerance.
    pub first: Option<Difference>,
    /// The largest distance between two samples.
    pub worst: Option<Difference>,
    /// How many samples are further apart than the tolerance.
    pub count: usize,
    /// Says why the two can't be compared fully: another length, rate or number of channels.
    pub shape: Option<String>,
}

impl Null {
    /// True if both sounds are the same within the tolerance.
    pub fn passed(&self) -> bool {
        self.first.is_none() && self.shape.is_none()
    }
}

impl std::fmt::Display for Null {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        if self.passed() {
            return match self.worst {
                Some(w) if w.size > 0.0 => write!(f, "The same within the tolerance. Largest difference {:e} at sample {}.", w.size, w.sample),
                _ => write!(f, "Exactly the same."),
            };
        }
        let mut gap = "";
        if let Some(s) = &self.shape {
            write!(f, "{s}")?;
            gap = " ";
        }
        if let (Some(a), Some(w)) = (self.first, self.worst) {
            write!(
                f,
                "{gap}Different from sample {} on ({:.4} s, channel {}, by {:e}). {} samples differ, the most by {:e} at sample {}.",
                a.sample, a.seconds, a.channel + 1, a.size, self.count, w.size, w.sample
            )?;
        }
        Ok(())
    }
}

/// Compares two sounds sample by sample. `tolerance` 0 means bit for bit the same level.
///
/// A NaN on one side only always counts as a difference (of infinite size).
pub fn null_test(a: &Audio, b: &Audio, tolerance: f32) -> Null {
    let shape = if a.sample_rate != b.sample_rate {
        Some(format!("The sample rates differ: {} and {} Hz.", a.sample_rate, b.sample_rate))
    } else if a.channels.len() != b.channels.len() {
        Some(format!("The numbers of channels differ: {} and {}.", a.channels.len(), b.channels.len()))
    } else if a.frames() != b.frames() {
        Some(format!("The lengths differ: {} and {} samples.", a.frames(), b.frames()))
    } else {
        None
    };
    let mut null = Null { first: None, worst: None, count: 0, shape };
    for i in 0..a.frames().min(b.frames()) {
        for (c, (x, y)) in a.channels.iter().zip(&b.channels).enumerate() {
            let (x, y) = (x[i], y[i]);
            let size = if x == y || (x.is_nan() && y.is_nan()) {
                0.0
            } else if (x - y).is_finite() {
                (x - y).abs()
            } else {
                f32::INFINITY
            };
            let d = Difference { sample: i, seconds: i as f64 / a.sample_rate, channel: c, size };
            if null.worst.is_none_or(|w| size > w.size) {
                null.worst = Some(d);
            }
            if size > tolerance {
                null.count += 1;
                null.first.get_or_insert(d);
            }
        }
    }
    null
}

/// Finds where clicks and drum hits begin, as sample positions.
///
/// A hit begins where the level passes 5 % of the loudest sample and is at least twice as loud as what is
/// still ringing from before. Two hits are at least 30 ms apart.
pub fn onsets(a: &Audio) -> Vec<usize> {
    let floor = (a.peak() * 0.05).max(1e-4);
    let gap = (a.sample_rate * 0.03) as usize;
    let fade = (-1.0 / (a.sample_rate * 0.05)).exp() as f32;
    let (mut ringing, mut found) = (0f32, Vec::<usize>::new());
    for i in 0..a.frames() {
        let level = a.channels.iter().fold(0f32, |m, ch| m.max(ch[i].abs()));
        if level > floor && level > 2.0 * ringing && found.last().is_none_or(|l| i - l >= gap) {
            found.push(i);
        }
        ringing = (ringing * fade).max(level);
    }
    found
}

/// Compares two lists of onsets. `Ok` is the largest shift in samples; `Err` says in a sentence what is wrong.
pub fn compare_onsets(a: &[usize], b: &[usize], within: usize) -> std::result::Result<usize, String> {
    if a.len() != b.len() {
        let at = a.iter().zip(b).position(|(x, y)| x.abs_diff(*y) > within).unwrap_or(a.len().min(b.len()));
        let place = |l: &[usize]| l.get(at).map_or("nothing".into(), |s| format!("sample {s}"));
        return Err(format!("{} hits against {}; they part at hit {}: {} against {}.", a.len(), b.len(), at + 1, place(a), place(b)));
    }
    let worst = a.iter().zip(b).enumerate().max_by_key(|(_, (x, y))| x.abs_diff(**y));
    match worst {
        Some((i, (x, y))) if x.abs_diff(*y) > within => {
            Err(format!("Hit {} is at sample {x} against {y}: {} samples apart, allowed are {within}.", i + 1, x.abs_diff(*y)))
        }
        Some((_, (x, y))) => Ok(x.abs_diff(*y)),
        None => Ok(0),
    }
}
