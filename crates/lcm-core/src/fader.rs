//! Compact headlight ramping and remote/local brightness arbitration.
use core::num::NonZeroU8;

use crate::anim::tri_wave;
use crate::{Headlight, LcmBrightness, Percent};

/// Smoothly tracks a signed headlight target without changing direction under load.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HeadlightFader {
    current: Headlight,
    target: Headlight,
    step_rate: NonZeroU8,
    phase: u8,
}

impl HeadlightFader {
    /// Create a fader with an initial level and a per-tick ramp step (`1..=100`).
    #[must_use]
    pub const fn new(initial: Headlight, step_rate: NonZeroU8) -> Self {
        Self {
            current: initial,
            target: initial,
            step_rate,
            phase: 0,
        }
    }

    /// Set the requested signed headlight level.
    pub fn set_target(&mut self, target: Headlight) {
        self.target = target;
    }

    /// Return the currently ramped signed headlight level.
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
        let current = self.current.signed_percent();
        let target = self.target.signed_percent();
        if current != 0 && target != 0 && (current < 0) != (target < 0) {
            self.current = signed_level(approach_zero(current, self.step_rate.get().min(100)));
        } else {
            self.current = signed_level(approach(current, target, self.step_rate.get().min(100)));
        }
        self.phase = self.phase.wrapping_add(1);
        if dozing {
            let level = self.current.signed_percent();
            let magnitude = level.unsigned_abs();
            let breath = tri_wave(self.phase);
            let modulated = ((u16::from(magnitude) * u16::from(breath)) >> 8).to_le_bytes()[0];
            return directed(level, modulated);
        }
        self.current
    }
}

#[inline(always)]
fn approach(current: i8, target: i8, step: u8) -> i8 {
    let amount = step.min(current.abs_diff(target));
    if current < target {
        current + amount.cast_signed()
    } else {
        current - amount.cast_signed()
    }
}

#[inline(always)]
fn approach_zero(current: i8, step: u8) -> i8 {
    if current > 0 {
        current - step.min(current.cast_unsigned()).cast_signed()
    } else {
        current + step.min(current.unsigned_abs()).cast_signed()
    }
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

/// Tracks Refloat brightness and a temporary local button override.
///
/// Repeated phone samples equal to the last remote baseline leave a local preset
/// active. A newly changed remote triplet becomes the baseline and clears it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct BrightnessTracker {
    baseline: Option<LcmBrightness>,
    local_override: Option<LcmBrightness>,
}

impl BrightnessTracker {
    /// Create an empty tracker with no remote brightness sample yet.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            baseline: None,
            local_override: None,
        }
    }

    /// Return the last remote brightness baseline.
    #[must_use]
    pub const fn baseline(&self) -> Option<LcmBrightness> {
        self.baseline
    }

    /// Return the effective brightness, preferring a local override when set.
    #[must_use]
    pub const fn brightness(&self) -> Option<LcmBrightness> {
        match self.local_override {
            Some(value) => Some(value),
            None => self.baseline,
        }
    }

    /// Set a local button preset or toggle override.
    pub fn set_local(&mut self, brightness: LcmBrightness) {
        self.local_override = Some(brightness);
    }

    /// Clear the local override and return to the current remote baseline.
    pub fn clear_local(&mut self) {
        self.local_override = None;
    }

    /// Observe a phone brightness sample; a changed sample takes precedence locally.
    pub fn observe_remote(&mut self, remote: Option<LcmBrightness>) -> Option<LcmBrightness> {
        if let Some(value) = remote
            && self.baseline != Some(value)
        {
            self.baseline = Some(value);
            self.local_override = None;
        }
        self.brightness()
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
        let mut fader = HeadlightFader::new(Headlight::OFF, NonZeroU8::new(15).unwrap());
        fader.set_target(Headlight::forward(pct(40)));
        assert_eq!(fader.tick(false).signed_percent(), 15);
        assert_eq!(fader.tick(false).signed_percent(), 30);
        assert_eq!(fader.tick(false).signed_percent(), 40);
    }

    #[test]
    fn direction_crossfade_visits_off_before_reverse() {
        let mut fader =
            HeadlightFader::new(Headlight::forward(pct(20)), NonZeroU8::new(10).unwrap());
        fader.set_target(Headlight::reverse(pct(20)));
        assert_eq!(fader.tick(false).signed_percent(), 10);
        assert_eq!(fader.tick(false), Headlight::OFF);
        assert_eq!(fader.tick(false).signed_percent(), -10);
    }

    #[test]
    fn dozing_breathe_modulates_output_without_changing_direction() {
        let mut fader =
            HeadlightFader::new(Headlight::forward(pct(80)), NonZeroU8::new(1).unwrap());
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
    fn changed_remote_wins_but_unchanged_remote_preserves_local_override() {
        let mut tracker = BrightnessTracker::new();
        assert_eq!(
            tracker.observe_remote(Some(brightness(40))),
            Some(brightness(40))
        );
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
