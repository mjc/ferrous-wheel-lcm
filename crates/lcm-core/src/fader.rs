//! Compact headlight ramping and per-channel remote/local brightness arbitration.

use vesc_math::slew_toward_i8;

use crate::{Headlight, LcmBrightness, Percent};

/// Per-tick fade step for `500 ms` transitions at a `20 ms` tick cadence (`255 / 26 ≈ 10`).
const ENABLE_FADE_STEP: u8 = 10;
/// Idle dim target gain (`51 / 255 == 20%`, matching ALCM `IDLE_DEFAULT`).
const IDLE_DIM_GAIN: u8 = 51;
/// Per-tick idle dim step for `~500 ms` transitions (`(255 - 51) / 26 ≈ 8`).
const IDLE_FADE_STEP: u8 = 8;
/// Dozing breathe cycle length at a `20 ms` tick cadence (`300 * 20 ms == 6.0 s`).
const DOZE_PERIOD_TICKS: u16 = 300;
/// Half-period of the dozing breathe triangle wave (`3.0 s`).
const DOZE_HALF_PERIOD: u16 = DOZE_PERIOD_TICKS / 2;
/// Minimum doze factor (`64 / 255 ≈ 25%` of `IDLE_DIM_GAIN`, yielding `~5%` of target).
const DOZE_MIN_FACTOR: u8 = 64;
/// Shutdown warning flash cycle length at a `20 ms` tick cadence (`25 * 20 ms == 500 ms`).
const SHUTDOWN_PERIOD_TICKS: u16 = 25;
/// Half-period of the shutdown warning flash triangle wave.
const SHUTDOWN_HALF_TICKS: u16 = SHUTDOWN_PERIOD_TICKS / 2;
/// Sentinel indicating an unset per-channel brightness slot (`0..=100` are valid).
const UNSET: u8 = u8::MAX;
/// Riding brightness channel index.
const CH_RIDING: usize = 0;
/// Idle brightness channel index.
const CH_IDLE: usize = 1;
/// Status-bar brightness channel index.
const CH_STATUS: usize = 2;

/// Headlight modulation mode for the 20 ms ALCM 4-factor fader.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum HeadlightMode {
    /// Smooth slew to full requested brightness (`~500 ms` fade-in).
    #[default]
    Active,
    /// Smooth `~500 ms` fade down to `20%` of target (ALCM `IDLE_DEFAULT` dim).
    IdleDim,
    /// Smooth `6.0 s` triangle breathe between `5%` and `20%` of target.
    Dozing,
    /// `500 ms` `0..=100%` warning flash during guarded shutdown.
    ShuttingDown,
    /// Smooth `~500 ms` fade-out to `0%`.
    Off,
}

/// Smoothly tracks a signed headlight target with 4-factor ALCM modulation:
/// direction-safe target slew, enable fade, idle dim, and doze/shutdown modulation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HeadlightFader<const STEP_RATE: u8 = 8> {
    current: Headlight,
    target: Headlight,
    enable_gain: u8,
    idle_gain: u8,
    phase: u16,
    last_mode: HeadlightMode,
}

impl<const STEP_RATE: u8> HeadlightFader<STEP_RATE> {
    /// Create a fader with an initial level and compile-time per-tick ramp step (`1..=100`).
    #[must_use]
    pub const fn new(initial: Headlight) -> Self {
        const {
            assert!(STEP_RATE >= 1 && STEP_RATE <= 100);
        }
        Self {
            current: initial,
            target: initial,
            enable_gain: u8::MAX,
            idle_gain: u8::MAX,
            phase: 0,
            last_mode: HeadlightMode::Active,
        }
    }

    /// Set the requested signed headlight level.
    pub fn set_target(&mut self, target: Headlight) {
        self.target = target;
    }

    /// Return the currently ramped signed headlight level before mode scaling.
    #[must_use]
    pub const fn current(&self) -> Headlight {
        self.current
    }

    /// Return the current requested signed headlight level.
    #[must_use]
    pub const fn target(&self) -> Headlight {
        self.target
    }

    /// Advance one ramp tick and return the output, optionally applying dozing breathe.
    pub fn tick(&mut self, dozing: bool) -> Headlight {
        if dozing {
            self.tick_mode(HeadlightMode::Dozing)
        } else {
            self.tick_mode(HeadlightMode::Active)
        }
    }

    /// Advance one 20 ms tick using the explicit ALCM headlight mode.
    #[inline(never)]
    pub fn tick_mode(&mut self, mode: HeadlightMode) -> Headlight {
        if self.last_mode != mode {
            self.last_mode = mode;
            self.phase = 0;
        }
        if mode == HeadlightMode::Off {
            self.enable_gain = slew_toward_u8(self.enable_gain, 0, ENABLE_FADE_STEP);
            if self.enable_gain == 0 {
                self.current = Headlight::OFF;
                return Headlight::OFF;
            }
            return self.scaled_output(self.idle_gain);
        }

        self.slew_current();
        if mode == HeadlightMode::ShuttingDown {
            self.enable_gain = u8::MAX;
            let flash = shutdown_flash_gain(self.phase);
            self.phase = next_wrapped(self.phase, SHUTDOWN_PERIOD_TICKS);
            let sign = if self.current.signed_percent() < 0 {
                -1
            } else {
                1
            };
            return directed(sign, scale_gain(Percent::MAX.get(), flash));
        }

        self.enable_gain = slew_toward_u8(self.enable_gain, u8::MAX, ENABLE_FADE_STEP);
        let idle_target = if mode == HeadlightMode::Active {
            u8::MAX
        } else {
            IDLE_DIM_GAIN
        };
        self.idle_gain = slew_toward_u8(self.idle_gain, idle_target, IDLE_FADE_STEP);

        let effective_idle = if mode == HeadlightMode::Dozing {
            let doze_factor = doze_breathe_factor(self.phase);
            self.phase = next_wrapped(self.phase, DOZE_PERIOD_TICKS);
            scale_gain(self.idle_gain, doze_factor)
        } else {
            self.idle_gain
        };
        self.scaled_output(effective_idle)
    }

    fn slew_current(&mut self) {
        let current = self.current.signed_percent();
        let target = self.target.signed_percent();
        let target = if current != 0 && target != 0 && (current < 0) != (target < 0) {
            0
        } else {
            target
        };
        self.current = signed_level(slew_toward_i8(current, target, STEP_RATE));
    }

    fn scaled_output(&self, idle_gain: u8) -> Headlight {
        let level = self.current.signed_percent();
        let magnitude = scale_gain(
            scale_gain(level.unsigned_abs(), self.enable_gain),
            idle_gain,
        );
        directed(level, magnitude)
    }
}

const fn slew_toward_u8(current: u8, target: u8, step: u8) -> u8 {
    if current < target {
        let next = current.saturating_add(step);
        if next > target { target } else { next }
    } else {
        let next = current.saturating_sub(step);
        if next < target { target } else { next }
    }
}

const fn next_wrapped(phase: u16, period: u16) -> u16 {
    let next = phase + 1;
    if next >= period { 0 } else { next }
}

/// Rounded fixed-point scaling by `gain / 255` without division (`gain = 255` is exact identity).
const fn scale_gain(val: u8, gain: u8) -> u8 {
    if val == 0 || gain == 0 {
        return 0;
    }
    let factor = u16::from_le_bytes([gain, 0]) + u16::from_le_bytes([gain >> 7, 0]);
    let product = u16::from_le_bytes([val, 0]) * factor + 128;
    product.to_le_bytes()[1]
}

/// 6.0 s triangle wave spanning `255 -> 64 -> 255` (starts at peak for seamless IdleDim entry).
#[inline(always)]
const fn doze_breathe_factor(phase: u16) -> u8 {
    let dist = if phase <= DOZE_HALF_PERIOD {
        phase
    } else {
        DOZE_PERIOD_TICKS - phase
    };
    // Exact `(dist * 191) / 150` over `0..=150` via `163 / 128` without division.
    let delta = ((dist * 163) >> 7).to_le_bytes()[0];
    let raw = u8::MAX.saturating_sub(delta);
    if raw < DOZE_MIN_FACTOR {
        DOZE_MIN_FACTOR
    } else {
        raw
    }
}

/// 500 ms triangle warning flash spanning `0..=255` over `25` ticks.
#[inline(always)]
const fn shutdown_flash_gain(phase: u16) -> u8 {
    let dist = if phase <= SHUTDOWN_HALF_TICKS {
        phase
    } else {
        SHUTDOWN_PERIOD_TICKS - phase
    };
    // Exact `(dist * 255) / 12` over `0..=12` via `85 / 4` without division.
    ((dist * 85) >> 2).to_le_bytes()[0]
}

#[inline(always)]
fn signed_level(value: i8) -> Headlight {
    if value < 0 {
        directed(-1, value.unsigned_abs())
    } else {
        directed(1, value.cast_unsigned())
    }
}

#[inline(always)]
fn directed(sign: i8, magnitude: u8) -> Headlight {
    let percent = Percent::try_new(magnitude).unwrap_or(Percent::MAX);
    if magnitude == 0 {
        Headlight::OFF
    } else if sign < 0 {
        Headlight::reverse(percent)
    } else {
        Headlight::forward(percent)
    }
}

/// Tracks Refloat brightness baselines and active overrides independently per channel.
///
/// The first remote observation for a channel records its baseline without
/// clobbering local/saved preferences. Later remote changes adopt only the
/// channel(s) that changed from their baseline; local overrides replace only
/// their target channel(s) until a matching remote channel changes again.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BrightnessTracker {
    baseline: [u8; 3],
    active: [u8; 3],
}

impl Default for BrightnessTracker {
    fn default() -> Self {
        Self::new()
    }
}

impl BrightnessTracker {
    /// Create an empty tracker with no remote brightness sample yet.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            baseline: [UNSET; 3],
            active: [UNSET; 3],
        }
    }

    /// Return the last remote brightness baseline when all three channels are known.
    #[must_use]
    pub const fn baseline(&self) -> Option<LcmBrightness> {
        match (
            Percent::try_new(self.baseline[CH_RIDING]),
            Percent::try_new(self.baseline[CH_IDLE]),
            Percent::try_new(self.baseline[CH_STATUS]),
        ) {
            (Some(riding), Some(idle), Some(status)) => {
                Some(LcmBrightness::new(riding, idle, status))
            }
            _ => None,
        }
    }

    /// Return the effective brightness triplet when at least one channel has an
    /// active local or changed-remote override.
    #[must_use]
    pub const fn brightness(&self) -> Option<LcmBrightness> {
        if self.active[CH_RIDING] == UNSET
            && self.active[CH_IDLE] == UNSET
            && self.active[CH_STATUS] == UNSET
        {
            return None;
        }
        let riding_raw = if self.active[CH_RIDING] != UNSET {
            self.active[CH_RIDING]
        } else {
            self.baseline[CH_RIDING]
        };
        let idle_raw = if self.active[CH_IDLE] != UNSET {
            self.active[CH_IDLE]
        } else {
            self.baseline[CH_IDLE]
        };
        let status_raw = if self.active[CH_STATUS] != UNSET {
            self.active[CH_STATUS]
        } else {
            self.baseline[CH_STATUS]
        };
        match (
            Percent::try_new(riding_raw),
            Percent::try_new(idle_raw),
            Percent::try_new(status_raw),
        ) {
            (Some(riding), Some(idle), Some(status)) => {
                Some(LcmBrightness::new(riding, idle, status))
            }
            _ => None,
        }
    }

    /// Return the effective riding or idle headlight brightness, falling back to `saved`.
    #[must_use]
    pub const fn effective_headlight(&self, saved: Percent, safe: bool) -> Percent {
        let raw = if safe {
            self.active[CH_IDLE]
        } else {
            self.active[CH_RIDING]
        };
        match Percent::try_new(raw) {
            Some(percent) => percent,
            None => saved,
        }
    }

    /// Return the effective status-bar brightness, falling back to `saved`.
    #[must_use]
    pub const fn effective_status(&self, saved: Percent) -> Percent {
        match Percent::try_new(self.active[CH_STATUS]) {
            Some(percent) => percent,
            None => saved,
        }
    }

    /// Set a local override across all three brightness channels.
    pub fn set_local(&mut self, brightness: LcmBrightness) {
        self.active[CH_RIDING] = brightness.riding().get();
        self.active[CH_IDLE] = brightness.idle().get();
        self.active[CH_STATUS] = brightness.status().get();
    }

    /// Set a local override for riding and idle headlight brightness only,
    /// leaving status-bar brightness untouched.
    pub fn set_local_headlight(&mut self, percent: Percent) {
        let raw = percent.get();
        self.active[CH_RIDING] = raw;
        self.active[CH_IDLE] = raw;
    }

    /// Set a local override for status-bar brightness only, leaving headlight
    /// channels untouched.
    pub fn set_local_status(&mut self, percent: Percent) {
        self.active[CH_STATUS] = percent.get();
    }

    /// Observe a phone brightness sample.
    ///
    /// The first observation records each channel's baseline without setting an
    /// active override. Later observations adopt only channels whose value
    /// changed from their last-seen baseline.
    pub fn observe_remote(&mut self, remote: Option<LcmBrightness>) -> Option<LcmBrightness> {
        if let Some(value) = remote {
            self.observe_channel(CH_RIDING, value.riding());
            self.observe_channel(CH_IDLE, value.idle());
            self.observe_channel(CH_STATUS, value.status());
        }
        self.brightness()
    }

    #[inline(always)]
    fn observe_channel(&mut self, channel: usize, value: Percent) {
        let raw = value.get();
        if self.baseline[channel] == UNSET {
            self.baseline[channel] = raw;
        } else if self.baseline[channel] != raw {
            self.baseline[channel] = raw;
            self.active[channel] = raw;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pct(value: u8) -> Percent {
        Percent::try_new(value).expect("percentage is valid")
    }
    fn brightness(value: u8) -> LcmBrightness {
        LcmBrightness::new(pct(value), pct(value), pct(value))
    }

    #[test]
    fn ramps_smoothly_to_target() {
        let mut fader = HeadlightFader::<15>::new(Headlight::OFF);
        fader.set_target(Headlight::forward(pct(40)));
        assert_eq!(fader.tick(false).signed_percent(), 15);
        assert_eq!(fader.tick(false).signed_percent(), 30);
        assert_eq!(fader.tick(false).signed_percent(), 40);
    }

    #[test]
    fn direction_crossfade_visits_off_before_reverse() {
        let mut fader = HeadlightFader::<10>::new(Headlight::forward(pct(20)));
        fader.set_target(Headlight::reverse(pct(20)));
        assert_eq!(fader.tick(false).signed_percent(), 10);
        assert_eq!(fader.tick(false), Headlight::OFF);
        assert_eq!(fader.tick(false).signed_percent(), -10);
    }

    #[test]
    fn dozing_breathe_modulates_output_without_changing_direction() {
        let mut fader = HeadlightFader::<1>::new(Headlight::forward(pct(80)));
        let mut low = u8::MAX;
        let mut high = 0;
        for _ in 0..128 {
            let level = fader.tick(true).signed_percent().cast_unsigned();
            low = low.min(level);
            high = high.max(level);
        }
        assert!(low < high);
        assert!(high <= 80);
    }

    #[test]
    fn dozing_breathes_between_5_and_20_percent_over_6s_cycle() {
        let mut fader = HeadlightFader::<8>::new(Headlight::forward(pct(100)));
        // Settle into IdleDim first (~500 ms).
        for _ in 0..30 {
            let _ = fader.tick_mode(HeadlightMode::IdleDim);
        }
        let mut low = u8::MAX;
        let mut high = 0;
        for _ in 0..DOZE_PERIOD_TICKS {
            let level = fader
                .tick_mode(HeadlightMode::Dozing)
                .signed_percent()
                .cast_unsigned();
            low = low.min(level);
            high = high.max(level);
        }
        assert_eq!(low, 5);
        assert_eq!(high, 20);
    }

    #[test]
    fn active_idle_dim_and_off_fade_smoothly_in_500ms() {
        let mut fader = HeadlightFader::<8>::new(Headlight::forward(pct(100)));
        // Active stays at full target.
        assert_eq!(fader.tick_mode(HeadlightMode::Active).signed_percent(), 100);

        // IdleDim fades smoothly down to 20% over ~26 ticks (520 ms).
        let first_dim = fader.tick_mode(HeadlightMode::IdleDim).signed_percent();
        assert!(first_dim > 20 && first_dim < 100);
        let mut last = first_dim;
        for _ in 0..25 {
            last = fader.tick_mode(HeadlightMode::IdleDim).signed_percent();
        }
        assert_eq!(last, 20);

        // Active fades smoothly back up to 100%.
        let first_up = fader.tick_mode(HeadlightMode::Active).signed_percent();
        assert!(first_up > 20 && first_up < 100);
        for _ in 0..25 {
            last = fader.tick_mode(HeadlightMode::Active).signed_percent();
        }
        assert_eq!(last, 100);

        // Off fades smoothly to 0% over 26 ticks instead of hard cutting.
        fader.set_target(Headlight::OFF);
        let first_off = fader.tick_mode(HeadlightMode::Off).signed_percent();
        assert!(first_off > 0 && first_off < 100);
        for _ in 0..25 {
            last = fader.tick_mode(HeadlightMode::Off).signed_percent();
        }
        assert_eq!(last, 0);
        assert_eq!(fader.current(), Headlight::OFF);
    }

    #[test]
    fn shutdown_mode_flashes_full_range_every_500ms() {
        let mut fader = HeadlightFader::<8>::new(Headlight::forward(pct(20)));
        let mut low = u8::MAX;
        let mut high = 0;
        for _ in 0..SHUTDOWN_PERIOD_TICKS {
            let level = fader
                .tick_mode(HeadlightMode::ShuttingDown)
                .signed_percent()
                .cast_unsigned();
            low = low.min(level);
            high = high.max(level);
        }
        assert_eq!(low, 0);
        assert_eq!(high, 100);

        // Reverse direction is preserved during shutdown flash.
        let mut rev = HeadlightFader::<8>::new(Headlight::reverse(pct(50)));
        let mut saw_negative = false;
        for _ in 0..SHUTDOWN_PERIOD_TICKS {
            if rev.tick_mode(HeadlightMode::ShuttingDown).signed_percent() < 0 {
                saw_negative = true;
            }
        }
        assert!(saw_negative);
    }

    #[test]
    fn first_remote_sample_records_baseline_without_clobbering_saved() {
        let mut tracker = BrightnessTracker::new();
        assert_eq!(tracker.baseline(), None);
        assert_eq!(tracker.brightness(), None);
        assert_eq!(tracker.observe_remote(Some(brightness(40))), None);
        assert_eq!(tracker.baseline(), Some(brightness(40)));
        assert_eq!(tracker.effective_headlight(pct(100), false), pct(100));
        assert_eq!(tracker.effective_headlight(pct(65), true), pct(65));
        assert_eq!(tracker.effective_status(pct(20)), pct(20));

        // Unchanged sample still leaves saved values intact.
        assert_eq!(tracker.observe_remote(Some(brightness(40))), None);
        assert_eq!(tracker.effective_headlight(pct(100), false), pct(100));
        assert_eq!(tracker.effective_status(pct(20)), pct(20));
    }

    #[test]
    fn independent_channel_updates_and_local_overrides() {
        let mut tracker = BrightnessTracker::new();
        let initial = LcmBrightness::new(pct(80), pct(60), pct(30));
        assert_eq!(tracker.observe_remote(Some(initial)), None);

        // Local headlight override does not touch status brightness.
        tracker.set_local_headlight(pct(45));
        assert_eq!(tracker.effective_headlight(pct(100), false), pct(45));
        assert_eq!(tracker.effective_headlight(pct(100), true), pct(45));
        assert_eq!(tracker.effective_status(pct(20)), pct(20));

        // Local status override does not touch headlight brightness.
        tracker.set_local_status(pct(15));
        assert_eq!(tracker.effective_headlight(pct(100), false), pct(45));
        assert_eq!(tracker.effective_status(pct(20)), pct(15));

        // Changing only remote riding adopts riding while preserving idle and status overrides.
        let riding_changed = LcmBrightness::new(pct(90), pct(60), pct(30));
        let _ = tracker.observe_remote(Some(riding_changed));
        assert_eq!(tracker.baseline(), Some(riding_changed));
        assert_eq!(tracker.effective_headlight(pct(100), false), pct(90));
        assert_eq!(tracker.effective_headlight(pct(100), true), pct(45));
        assert_eq!(tracker.effective_status(pct(20)), pct(15));

        // Changing only remote status adopts status without touching headlight channels.
        let status_changed = LcmBrightness::new(pct(90), pct(60), pct(55));
        let _ = tracker.observe_remote(Some(status_changed));
        assert_eq!(tracker.effective_headlight(pct(100), false), pct(90));
        assert_eq!(tracker.effective_headlight(pct(100), true), pct(45));
        assert_eq!(tracker.effective_status(pct(20)), pct(55));
    }

    #[test]
    fn changed_remote_wins_but_unchanged_remote_preserves_local_override() {
        let mut tracker = BrightnessTracker::new();
        assert_eq!(tracker.observe_remote(Some(brightness(40))), None);
        tracker.set_local(brightness(70));
        assert_eq!(
            tracker.observe_remote(Some(brightness(40))),
            Some(brightness(70))
        );
        assert_eq!(
            tracker.observe_remote(Some(brightness(55))),
            Some(brightness(55))
        );
        assert_eq!(tracker.baseline(), Some(brightness(55)));
    }
}
