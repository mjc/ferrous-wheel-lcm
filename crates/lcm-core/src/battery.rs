//! Battery alert policy and board-agnostic VESC state-of-charge tracking.

use crate::Percent;

/// Battery alert state for display and animation policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BatteryAlert {
    /// At or above the low battery threshold (or not yet known).
    Normal,
    /// Below 10 percent (`6..=9%`), above [`Self::Critical`].
    Low,
    /// At or below 5 percent; callers may pulse this alert regardless of animation.
    Critical,
}

/// State-of-charge percentage below which the battery alert is low (idle red flash).
pub const LOW_BATTERY_ALERT_PERCENT: u8 = 10;

/// Niche-packed 1-byte board-agnostic state of charge (`0..=100%` or unknown).
///
/// Fed directly by VESC `COMM_GET_VALUES_SETUP_SELECTIVE` (`battery_level`),
/// eliminating hardcoded pack curves and cell-count heuristics across all
/// 15S/18S/20S/22S and custom VESC packs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BatterySoc(u8);

const _: () = assert!(core::mem::size_of::<BatterySoc>() == 1);

impl Default for BatterySoc {
    #[inline(always)]
    fn default() -> Self {
        Self::UNKNOWN
    }
}

impl BatterySoc {
    /// Sentinel value before any VESC `battery_level` reply has been received.
    pub const UNKNOWN: Self = Self(u8::MAX);
    /// Full-charge display threshold (`>= 99%`) valid across every cell count.
    pub const FULL_CHARGE_PCT: u8 = 99;

    /// Record a validated VESC `battery_level` percentage.
    #[inline(always)]
    pub fn observe(&mut self, percent: Percent) {
        self.0 = percent.get();
    }

    /// Return the known percentage, or `None` while [`Self::UNKNOWN`].
    #[inline(always)]
    #[must_use]
    pub const fn percent(self) -> Option<Percent> {
        Percent::try_new(self.0)
    }

    /// Return `true` when the pack is known to be at or above [`Self::FULL_CHARGE_PCT`].
    #[inline(always)]
    #[must_use]
    pub const fn is_full(self) -> bool {
        match self.percent() {
            Some(percent) => percent.get() >= Self::FULL_CHARGE_PCT,
            None => false,
        }
    }

    /// Derive the display alert level (`Unknown` never false-alarms).
    #[inline(always)]
    #[must_use]
    pub const fn alert(self) -> BatteryAlert {
        match self.0 {
            0..=5 => BatteryAlert::Critical,
            6..LOW_BATTERY_ALERT_PERCENT => BatteryAlert::Low,
            _ => BatteryAlert::Normal,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn battery_soc_is_one_byte_and_handles_unknown_alerts_and_full() {
        assert_eq!(core::mem::size_of::<BatterySoc>(), 1);
        let mut soc = BatterySoc::default();
        assert_eq!(soc.percent(), None);
        assert!(!soc.is_full());
        assert_eq!(soc.alert(), BatteryAlert::Normal);

        soc.observe(Percent::try_new(5).unwrap());
        assert_eq!(soc.percent().map(Percent::get), Some(5));
        assert_eq!(soc.alert(), BatteryAlert::Critical);
        assert!(!soc.is_full());

        soc.observe(Percent::try_new(6).unwrap());
        assert_eq!(soc.alert(), BatteryAlert::Low);

        soc.observe(Percent::try_new(LOW_BATTERY_ALERT_PERCENT - 1).unwrap());
        assert_eq!(soc.alert(), BatteryAlert::Low);

        soc.observe(Percent::try_new(LOW_BATTERY_ALERT_PERCENT).unwrap());
        assert_eq!(soc.alert(), BatteryAlert::Normal);

        soc.observe(Percent::try_new(20).unwrap());
        assert_eq!(soc.alert(), BatteryAlert::Normal);

        soc.observe(Percent::try_new(98).unwrap());
        assert_eq!(soc.alert(), BatteryAlert::Normal);
        assert!(!soc.is_full());

        soc.observe(Percent::try_new(99).unwrap());
        assert!(soc.is_full());
    }

    #[cfg(not(target_arch = "arm"))]
    mod properties;
}
