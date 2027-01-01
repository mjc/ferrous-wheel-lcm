//! Compact headlight ramping and per-channel remote/local brightness arbitration.

use vesc_math::slew_toward_i8;

use crate::{Headlight, LcmBrightness, Percent, anim::tri_wave};

/// Per-tick fade step for `500 ms` transitions at a `20 ms` tick cadence (`255 / 26 ≈ 10`).
const ENABLE_FADE_STEP: u8 = 10;
/// Idle dim attenuation (`255 - 51 == 204`, leaving `51 / 255 == 20%`, matching ALCM `IDLE_DEFAULT`).
const IDLE_DIM_ATT: u8 = u8::MAX - 51;
/// Per-tick idle dim step for `~500 ms` transitions (`(255 - 51) / 26 ≈ 8`).
const IDLE_FADE_STEP: u8 = 8;
/// Dozing breathe cycle length at a `20 ms` tick cadence (`300 * 20 ms == 6.0 s`).
#[cfg(test)]
const DOZE_PERIOD_TICKS: u16 = 300;
/// Phase-accumulator increment per 20 ms tick for `6.0 s` doze breathe (`65536 / 300 ≈ 219`).
const DOZE_PHASE_STEP: u16 = 219;
/// Minimum doze factor (`64 / 255 ≈ 25%` of `IDLE_DIM_GAIN`, yielding `~5%` of target).
const DOZE_MIN_FACTOR: u8 = 64;
/// Shutdown warning flash cycle length at a `20 ms` tick cadence (`~500 ms`).
#[cfg(test)]
const SHUTDOWN_PERIOD_TICKS: u16 = 25;
/// Phase-accumulator increment per 20 ms tick for `~500 ms` shutdown flash (`65536 / 24 = 2731`).
const SHUTDOWN_PHASE_STEP: u16 = 2_731;
/// Compact optional brightness value; `0..=100` are valid and `u8::MAX` is empty.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct OptionalSlot(u8);

impl OptionalSlot {
    const EMPTY: Self = Self(u8::MAX);

    #[inline(always)]
    const fn get(self) -> Option<Percent> {
        Percent::try_new(self.0)
    }

    #[inline(always)]
    fn set(&mut self, value: Percent) {
        self.0 = value.get();
    }

    #[inline(always)]
    const fn is_empty(self) -> bool {
        self.0 == u8::MAX
    }

    #[inline(always)]
    const fn equals(self, value: Percent) -> bool {
        self.0 == value.get()
    }
}

/// Baseline and active override for one independent brightness channel.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Channel {
    baseline: OptionalSlot,
    active: OptionalSlot,
}

impl Channel {
    const EMPTY: Self = Self {
        baseline: OptionalSlot::EMPTY,
        active: OptionalSlot::EMPTY,
    };

    #[inline(always)]
    fn observe(&mut self, value: Percent) {
        if self.baseline.is_empty() {
            self.baseline.set(value);
        } else if !self.baseline.equals(value) {
            self.baseline.set(value);
            self.active.set(value);
        }
    }
}

// The property-test reference model still represents its expected values as an array.
#[cfg(test)]
const CH_RIDING: usize = 0;
#[cfg(test)]
const CH_IDLE: usize = 1;
#[cfg(test)]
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
#[repr(C, align(4))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HeadlightFader<const STEP_RATE: u8 = 8> {
    phase: u16,
    current: Headlight,
    enable_att: u8,
    idle_att: u8,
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
            enable_att: 0,
            idle_att: 0,
            phase: 0,
            last_mode: HeadlightMode::Active,
        }
    }

    /// Return the currently ramped signed headlight level before mode scaling.
    #[must_use]
    pub const fn current(&self) -> Headlight {
        self.current
    }

    /// Advance one 20 ms tick toward `target` using the explicit ALCM headlight mode.
    #[inline(never)]
    pub fn tick_mode(&mut self, target: Headlight, mode: HeadlightMode) -> Headlight {
        if self.last_mode != mode {
            self.last_mode = mode;
            self.phase = 0;
        }
        if mode == HeadlightMode::Off {
            if self.enable_att >= u8::MAX - ENABLE_FADE_STEP {
                self.enable_att = u8::MAX;
                self.current = Headlight::OFF;
                return Headlight::OFF;
            }
            self.enable_att += ENABLE_FADE_STEP;
            return self.scaled_output(u8::MAX - self.idle_att);
        }

        self.slew_current(target);
        if mode == HeadlightMode::ShuttingDown {
            self.enable_att = 0;
            let flash = tri_wave(self.phase.to_le_bytes()[1]);
            self.phase = self.phase.wrapping_add(SHUTDOWN_PHASE_STEP);
            let sign = self.current.signed_percent();
            return directed(sign, scale_gain(Percent::MAX.get(), flash));
        }

        self.enable_att = self.enable_att.saturating_sub(ENABLE_FADE_STEP);
        self.idle_att = if mode == HeadlightMode::Active {
            self.idle_att.saturating_sub(IDLE_FADE_STEP)
        } else {
            self.idle_att
                .saturating_add(IDLE_FADE_STEP)
                .min(IDLE_DIM_ATT)
        };

        let idle_gain = u8::MAX - self.idle_att;
        let effective_idle = if mode == HeadlightMode::Dozing {
            let wave = u8::MAX - tri_wave(self.phase.to_le_bytes()[1]);
            self.phase = self.phase.wrapping_add(DOZE_PHASE_STEP);
            let doze_factor = DOZE_MIN_FACTOR + scale_gain(u8::MAX - DOZE_MIN_FACTOR, wave);
            scale_gain(idle_gain, doze_factor)
        } else {
            idle_gain
        };
        self.scaled_output(effective_idle)
    }

    fn slew_current(&mut self, target: Headlight) {
        let current = self.current.signed_percent();
        let target = target.signed_percent();
        // Only opposite, nonzero directions give a negative product. Widen
        // first so even a full reversal (100 to -100) fits.
        let target = if i16::from(current) * i16::from(target) < 0 {
            0
        } else {
            target
        };
        self.current = Headlight::from_fader(slew_toward_i8(current, target, STEP_RATE));
    }

    fn scaled_output(&self, idle_gain: u8) -> Headlight {
        let level = self.current.signed_percent();
        let magnitude = scale_gain(
            scale_gain(level.unsigned_abs(), u8::MAX - self.enable_att),
            idle_gain,
        );
        directed(level, magnitude)
    }
}

/// Rounded fixed-point scaling by `gain / 255` without division (`gain = 255` is exact identity).
#[inline(never)]
const fn scale_gain(val: u8, gain: u8) -> u8 {
    let factor = u16::from_le_bytes([gain, 0]) + u16::from_le_bytes([gain >> 7, 0]);
    let product = u16::from_le_bytes([val, 0]) * factor + 128;
    product.to_le_bytes()[1]
}

#[inline(always)]
fn directed(sign: i8, magnitude: u8) -> Headlight {
    // Each gain is at most unity, so a scaled percentage is still bounded.
    let magnitude = magnitude.cast_signed();
    Headlight::from_fader(if sign < 0 { -magnitude } else { magnitude })
}

/// Tracks Refloat brightness baselines and active overrides independently per channel.
///
/// The first remote observation for a channel records its baseline without
/// clobbering local/saved preferences. Later remote changes adopt only the
/// channel(s) that changed from their baseline; local overrides replace only
/// their target channel(s) until a matching remote channel changes again.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BrightnessTracker {
    riding: Channel,
    idle: Channel,
    status: Channel,
}

const _: () = assert!(core::mem::size_of::<BrightnessTracker>() == 6);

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
            riding: Channel::EMPTY,
            idle: Channel::EMPTY,
            status: Channel::EMPTY,
        }
    }

    /// Return the effective riding or idle headlight brightness, falling back to `saved`.
    #[must_use]
    pub const fn effective_headlight(&self, saved: Percent, safe: bool) -> Percent {
        let active = if safe {
            self.idle.active
        } else {
            self.riding.active
        };
        match active.get() {
            Some(percent) => percent,
            None => saved,
        }
    }

    /// Return the effective status-bar brightness, falling back to `saved`.
    #[must_use]
    pub const fn effective_status(&self, saved: Percent) -> Percent {
        match self.status.active.get() {
            Some(percent) => percent,
            None => saved,
        }
    }

    /// Set a local override for riding and idle headlight brightness only,
    /// leaving status-bar brightness untouched.
    pub fn set_local_headlight(&mut self, percent: Percent) {
        self.riding.active.set(percent);
        self.idle.active.set(percent);
    }

    /// Observe a phone brightness sample.
    ///
    /// The first observation records each channel's baseline without setting an
    /// active override. Later observations adopt only channels whose value
    /// changed from their last-seen baseline.
    pub fn observe_remote(&mut self, remote: Option<LcmBrightness>) {
        if let Some(value) = remote {
            self.riding.observe(value.riding());
            self.idle.observe(value.idle());
            self.status.observe(value.status());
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
    fn attenuation_preserves_signed_percentage_bounds() {
        for level in -100_i8..=100 {
            for gain in 0..=u8::MAX {
                let magnitude = scale_gain(level.unsigned_abs(), gain);
                assert!(magnitude <= level.unsigned_abs());
                let actual = directed(level, magnitude);
                let percent = pct(magnitude);
                let expected = if level < 0 {
                    Headlight::reverse(percent)
                } else {
                    Headlight::forward(percent)
                };
                assert_eq!(actual, expected);
            }
        }
    }

    #[test]
    fn every_direction_change_slews_to_zero_first() {
        for current in -100_i8..=100 {
            for target in -100_i8..=100 {
                let mut fader = HeadlightFader::<2>::new(Headlight::from_signed_clamped(current));
                fader.slew_current(Headlight::from_signed_clamped(target));
                let stop = (current < 0 && target > 0) || (current > 0 && target < 0);
                let goal = if stop { 0 } else { target };
                assert_eq!(
                    fader.current().signed_percent(),
                    slew_toward_i8(current, goal, 2)
                );
            }
        }
    }

    #[test]
    fn ramps_smoothly_to_target() {
        let mut fader = HeadlightFader::<15>::new(Headlight::OFF);
        let target = Headlight::forward(pct(40));
        assert_eq!(
            fader
                .tick_mode(target, HeadlightMode::Active)
                .signed_percent(),
            15
        );
        assert_eq!(
            fader
                .tick_mode(target, HeadlightMode::Active)
                .signed_percent(),
            30
        );
        assert_eq!(
            fader
                .tick_mode(target, HeadlightMode::Active)
                .signed_percent(),
            40
        );
    }

    #[test]
    fn direction_crossfade_visits_off_before_reverse() {
        let mut fader = HeadlightFader::<10>::new(Headlight::forward(pct(20)));
        let target = Headlight::reverse(pct(20));
        assert_eq!(
            fader
                .tick_mode(target, HeadlightMode::Active)
                .signed_percent(),
            10
        );
        assert_eq!(
            fader.tick_mode(target, HeadlightMode::Active),
            Headlight::OFF
        );
        assert_eq!(
            fader
                .tick_mode(target, HeadlightMode::Active)
                .signed_percent(),
            -10
        );
    }

    #[test]
    fn dozing_breathe_modulates_output_without_changing_direction() {
        let mut fader = HeadlightFader::<1>::new(Headlight::forward(pct(80)));
        let mut low = u8::MAX;
        let mut high = 0;
        for _ in 0..128 {
            let level = fader
                .tick_mode(Headlight::forward(pct(100)), HeadlightMode::Dozing)
                .signed_percent()
                .cast_unsigned();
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
            let _ = fader.tick_mode(Headlight::forward(pct(100)), HeadlightMode::IdleDim);
        }
        let mut low = u8::MAX;
        let mut high = 0;
        for _ in 0..DOZE_PERIOD_TICKS {
            let level = fader
                .tick_mode(Headlight::forward(pct(100)), HeadlightMode::Dozing)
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
        assert_eq!(
            fader
                .tick_mode(Headlight::forward(pct(100)), HeadlightMode::Active)
                .signed_percent(),
            100
        );

        // IdleDim fades smoothly down to 20% over ~26 ticks (520 ms).
        let first_dim = fader
            .tick_mode(Headlight::forward(pct(100)), HeadlightMode::IdleDim)
            .signed_percent();
        assert!(first_dim > 20 && first_dim < 100);
        let mut last = first_dim;
        for _ in 0..25 {
            last = fader
                .tick_mode(Headlight::forward(pct(100)), HeadlightMode::IdleDim)
                .signed_percent();
        }
        assert_eq!(last, 20);

        // Active fades smoothly back up to 100%.
        let first_up = fader
            .tick_mode(Headlight::forward(pct(100)), HeadlightMode::Active)
            .signed_percent();
        assert!(first_up > 20 && first_up < 100);
        for _ in 0..25 {
            last = fader
                .tick_mode(Headlight::forward(pct(100)), HeadlightMode::Active)
                .signed_percent();
        }
        assert_eq!(last, 100);

        // Off fades smoothly to 0% over 26 ticks instead of hard cutting.
        let first_off = fader
            .tick_mode(Headlight::OFF, HeadlightMode::Off)
            .signed_percent();
        assert!(first_off > 0 && first_off < 100);
        for _ in 0..25 {
            last = fader
                .tick_mode(Headlight::OFF, HeadlightMode::Off)
                .signed_percent();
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
                .tick_mode(Headlight::forward(pct(100)), HeadlightMode::ShuttingDown)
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
            if rev
                .tick_mode(Headlight::reverse(pct(100)), HeadlightMode::ShuttingDown)
                .signed_percent()
                < 0
            {
                saw_negative = true;
            }
        }
        assert!(saw_negative);
    }

    #[test]
    fn first_remote_sample_records_baseline_without_clobbering_saved() {
        let mut tracker = BrightnessTracker::new();
        tracker.observe_remote(Some(brightness(40)));
        assert_eq!(tracker.effective_headlight(pct(100), false), pct(100));
        assert_eq!(tracker.effective_headlight(pct(65), true), pct(65));
        assert_eq!(tracker.effective_status(pct(20)), pct(20));

        // Unchanged sample still leaves saved values intact.
        tracker.observe_remote(Some(brightness(40)));
        assert_eq!(tracker.effective_headlight(pct(100), false), pct(100));
        assert_eq!(tracker.effective_status(pct(20)), pct(20));
    }

    #[test]
    fn independent_channel_updates_and_local_overrides() {
        let mut tracker = BrightnessTracker::new();
        let initial = LcmBrightness::new(pct(80), pct(60), pct(30));
        tracker.observe_remote(Some(initial));

        // Local headlight override does not touch status brightness.
        tracker.set_local_headlight(pct(45));
        assert_eq!(tracker.effective_headlight(pct(100), false), pct(45));
        assert_eq!(tracker.effective_headlight(pct(100), true), pct(45));
        assert_eq!(tracker.effective_status(pct(20)), pct(20));

        // Changing only remote riding adopts riding while preserving idle override.
        let riding_changed = LcmBrightness::new(pct(90), pct(60), pct(30));
        tracker.observe_remote(Some(riding_changed));
        assert_eq!(tracker.effective_headlight(pct(100), false), pct(90));
        assert_eq!(tracker.effective_headlight(pct(100), true), pct(45));
        assert_eq!(tracker.effective_status(pct(20)), pct(20));

        // Changing only remote status adopts status without touching headlight channels.
        let status_changed = LcmBrightness::new(pct(90), pct(60), pct(55));
        tracker.observe_remote(Some(status_changed));
        assert_eq!(tracker.effective_headlight(pct(100), false), pct(90));
        assert_eq!(tracker.effective_headlight(pct(100), true), pct(45));
        assert_eq!(tracker.effective_status(pct(20)), pct(55));
    }

    #[test]
    fn changed_remote_wins_but_unchanged_remote_preserves_local_override() {
        let mut tracker = BrightnessTracker::new();
        tracker.observe_remote(Some(brightness(40)));
        tracker.set_local_headlight(pct(70));
        tracker.observe_remote(Some(brightness(40)));
        assert_eq!(tracker.effective_headlight(pct(100), false), pct(70));
        assert_eq!(tracker.effective_headlight(pct(100), true), pct(70));
        tracker.observe_remote(Some(brightness(55)));
        assert_eq!(tracker.effective_headlight(pct(100), false), pct(55));
        assert_eq!(tracker.effective_headlight(pct(100), true), pct(55));
        assert_eq!(tracker.effective_status(pct(20)), pct(55));
    }

    #[cfg(not(target_arch = "arm"))]
    mod properties;
}
