//! PATCH: frame timer interval selection (see PATCHES.md).
//!
//! Pure functions so the rules can be unit tested on every platform. The platform backends query
//! the window state and apply the result to their timer.
#![allow(dead_code)] // each backend uses only a part of this module

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

/// Rate used when the display rate is unknown (macOS < 12, no screen) or not plausible.
pub(crate) const FALLBACK_FPS: f64 = 60.0;
/// Upper bound for a window that is visible but not key/focused.
pub(crate) const UNFOCUSED_MAX_FPS: f64 = 60.0;
/// Interval while the window is occluded, minimized or the view is hidden (~2 Hz).
pub(crate) const HIDDEN_INTERVAL: Duration = Duration::from_millis(500);
/// PATCH: how long a window counts as visible after it opened or got input, whatever
/// its occlusion state says (see [`active_grace`]).
pub(crate) const ACTIVE_GRACE: Duration = Duration::from_secs(1);
/// Display rates outside this range are treated as unknown.
const PLAUSIBLE_FPS: std::ops::RangeInclusive<f64> = 20.0..=500.0;

/// What the backend knows about the window when it picks the next timer interval.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct FrameState {
    /// The maximum refresh rate of the screen the window is on, if known.
    pub max_fps: Option<f64>,
    /// The window is the key window (receives keyboard input).
    pub focused: bool,
    /// The window is on screen: not occluded, not minimized, the view not hidden.
    pub visible: bool,
}

/// The display rate to pace frames at, after the fallback for unknown or implausible rates.
pub(crate) fn display_fps(max_fps: Option<f64>) -> f64 {
    match max_fps {
        Some(fps) if PLAUSIBLE_FPS.contains(&fps) => fps,
        _ => FALLBACK_FPS,
    }
}

/// The frame timer interval for a window state:
/// - hidden (occluded, minimized, view hidden): `HIDDEN_INTERVAL` (~2 Hz),
/// - visible but not focused: the display rate capped at `UNFOCUSED_MAX_FPS`,
/// - visible and focused: the display rate (fallback `FALLBACK_FPS`).
pub(crate) fn frame_interval(state: FrameState) -> Duration {
    if !state.visible {
        return HIDDEN_INTERVAL;
    }
    let mut fps = display_fps(state.max_fps);
    if !state.focused {
        fps = fps.min(UNFOCUSED_MAX_FPS);
    }
    Duration::from_secs_f64(1.0 / fps)
}

/// PATCH: whether a window is within [`ACTIVE_GRACE`] of its last activity (it opened
/// or got an input event). Such a window keeps the visible frame rate even when the OS reports
/// it occluded: the egui pass that follows a frame often asks for one or more immediate repaints
/// (layout settling, the first passes after open, the pass after a release), and the hidden
/// ~2 Hz timer would serve them only 500 ms later. A hidden window without input settles at the
/// hidden rate one grace period after its last activity.
pub(crate) fn active_grace(since_activity: Option<Duration>) -> bool {
    since_activity.is_some_and(|d| d < ACTIVE_GRACE)
}

/// Whether a timer that keeps its fixed interval should deliver a frame now (backends that do not
/// re-arm their timer, e.g. Windows' 15 ms `SetTimer`): always while visible; while hidden only
/// when `HIDDEN_INTERVAL` has passed since the last delivered frame (or none was delivered yet).
pub(crate) fn fixed_timer_frame_due(visible: bool, since_last_frame: Option<Duration>) -> bool {
    if visible {
        return true;
    }
    match since_last_frame {
        // A small slack so a 15 ms timer does not slip a whole tick past 500 ms.
        Some(elapsed) => elapsed + Duration::from_millis(8) >= HIDDEN_INTERVAL,
        None => true,
    }
}

/// Whether a running timer must be re-armed for a new interval: a relative change above 1 %
/// (rates such as 59.94 vs 60 Hz do not churn the timer).
pub(crate) fn interval_changed(current: Duration, wanted: Duration) -> bool {
    let (a, b) = (current.as_secs_f64(), wanted.as_secs_f64());
    (a - b).abs() > 0.01 * b
}

/// PATCH: delay of the frame that an input event (mouse, wheel, key) asks for.
/// Input never waits for the (possibly throttled) timer: the frame runs at once, unless a frame
/// already ran within `min_gap` (one display interval), then when that gap is over. A burst of
/// events therefore costs at most one extra pass per display frame.
pub(crate) fn input_frame_delay(since_last_frame: Option<Duration>, min_gap: Duration) -> Duration {
    match since_last_frame {
        Some(elapsed) if elapsed < min_gap => min_gap - elapsed,
        _ => Duration::ZERO,
    }
}

/// PATCH: input latency statistics of the process, see [`input_latency`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct InputLatency {
    /// Frames that followed at least one input event.
    pub frames: u64,
    /// Mean time from the first input event of a frame to the end of `on_frame`, microseconds.
    pub mean_us: u64,
    /// Maximum of the same, microseconds.
    pub max_us: u64,
}

static LAT_FRAMES: AtomicU64 = AtomicU64::new(0);
static LAT_SUM_US: AtomicU64 = AtomicU64::new(0);
static LAT_MAX_US: AtomicU64 = AtomicU64::new(0);

/// Records one input-to-frame-end time (the backends call this after `on_frame` returned for a
/// frame that had input pending; `on_frame` includes the egui pass, the render and the buffer
/// swap, so this is event delivery to present call, not to photons).
pub(crate) fn record_input_latency(latency: Duration) {
    let us = latency.as_micros().min(u64::MAX as u128) as u64;
    LAT_FRAMES.fetch_add(1, Ordering::Relaxed);
    LAT_SUM_US.fetch_add(us, Ordering::Relaxed);
    LAT_MAX_US.fetch_max(us, Ordering::Relaxed);
}

/// PATCH: input-to-present statistics since the last [`reset_input_latency`]
/// (all windows of the process). For logging and measurements; costs three atomics per frame.
pub fn input_latency() -> InputLatency {
    let frames = LAT_FRAMES.load(Ordering::Relaxed);
    let sum = LAT_SUM_US.load(Ordering::Relaxed);
    InputLatency {
        frames,
        mean_us: if frames == 0 { 0 } else { sum / frames },
        max_us: LAT_MAX_US.load(Ordering::Relaxed),
    }
}

/// Clears the statistics of [`input_latency`].
pub fn reset_input_latency() {
    LAT_FRAMES.store(0, Ordering::Relaxed);
    LAT_SUM_US.store(0, Ordering::Relaxed);
    LAT_MAX_US.store(0, Ordering::Relaxed);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn st(max_fps: Option<f64>, focused: bool, visible: bool) -> FrameState {
        FrameState { max_fps, focused, visible }
    }

    fn hz(d: Duration) -> f64 {
        (1.0 / d.as_secs_f64() * 1000.0).round() / 1000.0
    }

    #[test]
    fn focused_follows_the_display() {
        assert_eq!(hz(frame_interval(st(Some(120.0), true, true))), 120.0);
        assert_eq!(hz(frame_interval(st(Some(60.0), true, true))), 60.0);
        assert_eq!(hz(frame_interval(st(Some(144.0), true, true))), 144.0);
        assert_eq!(hz(frame_interval(st(Some(30.0), true, true))), 30.0);
    }

    #[test]
    fn unknown_or_implausible_rate_falls_back_to_60() {
        assert_eq!(hz(frame_interval(st(None, true, true))), 60.0);
        assert_eq!(hz(frame_interval(st(Some(0.0), true, true))), 60.0);
        assert_eq!(hz(frame_interval(st(Some(-1.0), true, true))), 60.0);
        assert_eq!(hz(frame_interval(st(Some(f64::NAN), true, true))), 60.0);
        assert_eq!(hz(frame_interval(st(Some(10_000.0), true, true))), 60.0);
    }

    #[test]
    fn unfocused_is_capped_at_60() {
        assert_eq!(hz(frame_interval(st(Some(120.0), false, true))), 60.0);
        assert_eq!(hz(frame_interval(st(Some(50.0), false, true))), 50.0);
        assert_eq!(hz(frame_interval(st(None, false, true))), 60.0);
    }

    #[test]
    fn hidden_is_about_2_hz_regardless_of_focus_and_display() {
        for focused in [false, true] {
            for fps in [None, Some(60.0), Some(120.0)] {
                assert_eq!(frame_interval(st(fps, focused, false)), HIDDEN_INTERVAL);
            }
        }
        assert_eq!(hz(HIDDEN_INTERVAL), 2.0);
    }

    #[test]
    fn fixed_timer_throttles_only_when_hidden() {
        let ms = Duration::from_millis;
        assert!(fixed_timer_frame_due(true, Some(ms(0))));
        assert!(fixed_timer_frame_due(true, None));
        assert!(fixed_timer_frame_due(false, None));
        assert!(!fixed_timer_frame_due(false, Some(ms(15))));
        assert!(!fixed_timer_frame_due(false, Some(ms(480))));
        assert!(fixed_timer_frame_due(false, Some(ms(495))));
        assert!(fixed_timer_frame_due(false, Some(ms(600))));
    }

    #[test]
    fn small_rate_changes_keep_the_timer() {
        let iv = |fps: f64| Duration::from_secs_f64(1.0 / fps);
        assert!(!interval_changed(iv(60.0), iv(59.94)));
        assert!(interval_changed(iv(60.0), iv(120.0)));
        assert!(interval_changed(iv(120.0), HIDDEN_INTERVAL));
        assert!(!interval_changed(HIDDEN_INTERVAL, HIDDEN_INTERVAL));
    }

    #[test]
    fn input_frames_run_at_once_unless_a_frame_just_ran() {
        let ms = Duration::from_millis;
        let gap = Duration::from_secs_f64(1.0 / 120.0);
        assert_eq!(input_frame_delay(None, gap), Duration::ZERO);
        assert_eq!(input_frame_delay(Some(ms(500)), gap), Duration::ZERO);
        assert_eq!(input_frame_delay(Some(gap), gap), Duration::ZERO);
        assert_eq!(input_frame_delay(Some(ms(3)), gap), gap - ms(3));
        assert_eq!(input_frame_delay(Some(ms(0)), gap), gap);
    }

    /// Worst-case wait of an input event for its frame (event uniform over time), old fixed
    /// 15 ms timer vs input frames, in an idle editor and in a burst at the display rate.
    #[test]
    fn input_wait_before_and_after() {
        let gap = Duration::from_secs_f64(1.0 / 120.0);
        // Before (upstream): the event waits for the next 15 ms tick: 0..15 ms, mean 7.5 ms.
        let before_max = Duration::from_millis(15);
        // After, idle (last frame long ago): no wait.
        assert_eq!(input_frame_delay(Some(Duration::from_millis(40)), gap), Duration::ZERO);
        // After, during a burst: at most one display interval after the previous frame.
        let worst = (0..=100)
            .map(|i| input_frame_delay(Some(gap.mul_f64(i as f64 / 100.0)), gap))
            .max()
            .unwrap();
        assert!(worst <= gap && gap < before_max);
    }

    #[test]
    fn latency_stats_accumulate() {
        reset_input_latency();
        record_input_latency(Duration::from_micros(1000));
        record_input_latency(Duration::from_micros(3000));
        let l = input_latency();
        assert_eq!((l.frames, l.mean_us, l.max_us), (2, 2000, 3000));
        reset_input_latency();
        assert_eq!(input_latency(), InputLatency::default());
    }

    #[test]
    fn active_grace_after_open_or_input() {
        assert!(!active_grace(None));
        assert!(active_grace(Some(Duration::ZERO)));
        assert!(active_grace(Some(Duration::from_millis(999))));
        assert!(!active_grace(Some(ACTIVE_GRACE)));
        // A hidden window in its grace period runs at the visible (unfocused) rate.
        let occluded_but_active = active_grace(Some(Duration::from_millis(10)));
        let state = st(Some(120.0), false, occluded_but_active);
        assert_eq!(frame_interval(state), Duration::from_secs_f64(1.0 / 60.0));
    }
}
