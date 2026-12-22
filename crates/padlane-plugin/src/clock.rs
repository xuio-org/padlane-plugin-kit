//! When the sound of a block leaves the plugin.
//!
//! The host calls `process` a little earlier or later each time. A delay-locked loop (F. Adriaensen, "Using
//! a DLL to filter time") turns these times into a steady start time per block, so that a playhead on a
//! screen doesn't tremble.

/// Nanoseconds of the Mac's monotonic clock (`CLOCK_UPTIME_RAW`), the clock Padlane Host uses too.
pub fn now_ns() -> u64 {
    let mut t = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: fills in the struct; this clock always exists on macOS.
    unsafe { libc::clock_gettime(libc::CLOCK_UPTIME_RAW, &mut t) };
    t.tv_sec as u64 * 1_000_000_000 + t.tv_nsec as u64
}

/// The steady clock of one plugin instance.
#[derive(Default)]
pub struct Clock {
    running: bool,
    /// Time of this block's first sample, and where the next block should start.
    start: f64,
    next: f64,
    /// Nanoseconds per sample as measured, and as the sample rate says.
    per_sample: f64,
    nominal: f64,
    /// Seconds since the clock was started: it follows quickly at first and slowly later.
    age: f64,
}

impl Clock {
    /// Starts again with the next block (after a pause, or for offline rendering).
    pub fn reset(&mut self) {
        self.running = false;
    }

    /// Call at the start of every block with the time of the call.
    pub fn block(&mut self, now: u64, frames: usize, sample_rate: f64) {
        let (now, n) = (now as f64, frames.max(1) as f64);
        let nominal = 1e9 / sample_rate.max(1.0);
        let error = now - self.next;
        let block = n * self.per_sample;
        if !self.running || nominal != self.nominal || error.abs() > (8.0 * block).max(50e6) {
            *self = Clock { running: true, start: now, next: now, per_sample: nominal, nominal, age: 0.0 };
        } else {
            let hz = if self.age < 2.0 { 2.0 } else if self.age < 10.0 { 0.5 } else { 0.05 };
            // Above 1 the loop would overshoot; only very long blocks get there.
            let omega = (std::f64::consts::TAU * hz * block * 1e-9).min(0.7);
            self.start = self.next + std::f64::consts::SQRT_2 * omega * error;
            self.per_sample = (self.per_sample + omega * omega * error / n).clamp(nominal * 0.99, nominal * 1.01);
        }
        self.next = self.start + n * self.per_sample;
        self.age += n * nominal * 1e-9;
    }

    /// The time at which a sample of this block leaves the plugin.
    pub fn at_ns(&self, sample: usize) -> u64 {
        (self.start + sample as f64 * self.per_sample).max(0.0) as u64
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trembling_calls_give_a_steady_time() {
        let (mut c, sr, frames) = (Clock::default(), 48_000.0, 128);
        let mut seed = 1u64;
        let mut worst = 0.0f64;
        for i in 0..20_000u64 {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            let late = (seed >> 33) as f64 / (1u64 << 31) as f64 * 1e6; // 0 to 1 ms
            let ideal = 1e12 + i as f64 * frames as f64 / sr * 1e9;
            c.block((ideal + late) as u64, frames, sr);
            if i > 8_000 {
                worst = worst.max((c.at_ns(0) as f64 - ideal - 0.5e6).abs());
            }
        }
        assert!(worst < 0.1e6, "{worst} ns");
        assert!((c.at_ns(48) - c.at_ns(0)).abs_diff(1_000_000) < 100);
        c.block(5e12 as u64, frames, sr);
        assert_eq!(c.at_ns(0), 5e12 as u64, "a pause starts it again");
    }
}
