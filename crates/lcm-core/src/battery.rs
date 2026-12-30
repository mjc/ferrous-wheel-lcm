//! Fixed point battery percentage and load sag estimate.

use vesc_units::{CentiampCurrent, DecivoltVoltage, MilliohmResistance};

use crate::{Board, Decivolts, Percent};

/// Battery alert state for display and animation policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BatteryAlert {
    /// Above the low battery threshold (or not yet known).
    Normal,
    /// At or below 20 percent.
    Low,
    /// At or below 5 percent; callers may pulse this alert regardless of animation.
    Critical,
}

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

    /// Construct a known state of charge from a validated percentage.
    #[inline(always)]
    #[must_use]
    pub const fn from_percent(percent: Percent) -> Self {
        Self(percent.get())
    }

    /// Record a validated VESC `battery_level` percentage.
    #[inline(always)]
    pub fn observe(&mut self, percent: Percent) {
        self.0 = percent.get();
    }

    /// Return `true` once at least one valid VESC `battery_level` has been observed.
    #[inline(always)]
    #[must_use]
    pub const fn is_known(self) -> bool {
        self.0 <= 100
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
        self.0 <= 100 && self.0 >= Self::FULL_CHARGE_PCT
    }

    /// Derive the display alert level (`Unknown` never false-alarms).
    #[inline(always)]
    #[must_use]
    pub const fn alert(self) -> BatteryAlert {
        if self.0 > 100 {
            BatteryAlert::Normal
        } else if self.0 <= 5 {
            BatteryAlert::Critical
        } else if self.0 <= 20 {
            BatteryAlert::Low
        } else {
            BatteryAlert::Normal
        }
    }
}

/// One battery reading after filtering and optional IR compensation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BatteryEstimate {
    /// Estimated state of charge, 0 through 100 percent.
    pub percent: Percent,
    /// Filtered pack voltage in tenths of a volt.
    pub filtered_dv: u16,
    /// Battery alert threshold state.
    pub alert: BatteryAlert,
}

/// EMA voltage filter with pack resistance compensation.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct BatteryEstimator {
    filtered_dv: Option<u16>,
}

const MAX_SAG_CURRENT_CA: u32 = 20_000;
const R_180_MOHM: MilliohmResistance = MilliohmResistance::from_milliohms(180);
const R_220_MOHM: MilliohmResistance = MilliohmResistance::from_milliohms(220);
const R_240_MOHM: MilliohmResistance = MilliohmResistance::from_milliohms(240);
const R_260_MOHM: MilliohmResistance = MilliohmResistance::from_milliohms(260);

const fn u16_to_u32(v: u16) -> u32 {
    let [lo, hi] = v.to_le_bytes();
    u32::from_le_bytes([lo, hi, 0, 0])
}

/// Pack internal resistance used for load-sag compensation.
#[must_use]
pub const fn pack_resistance(board: Board) -> MilliohmResistance {
    match board {
        Board::PintV | Board::Xrv | Board::Adv2 | Board::Atom => R_180_MOHM,
        Board::Gtv => R_220_MOHM,
        Board::AdvP42a => R_240_MOHM,
        Board::AdvDg40 => R_260_MOHM,
    }
}

#[inline]
const fn sag_drop_dv(board: Board, current: CentiampCurrent) -> DecivoltVoltage {
    // Compile-time reduced ratios (`9/500`, `11/500`, `3/125`, `13/500`) stay
    // well below 520 dV at 200 A while avoiding the general `u32 / 10_000` path.
    match board {
        Board::PintV | Board::Xrv | Board::Adv2 | Board::Atom => current
            .voltage_drop_floor::<{ u16_to_u32(R_180_MOHM.as_milliohms()) }, MAX_SAG_CURRENT_CA>(),
        Board::Gtv => current
            .voltage_drop_floor::<{ u16_to_u32(R_220_MOHM.as_milliohms()) }, MAX_SAG_CURRENT_CA>(),
        Board::AdvP42a => current
            .voltage_drop_floor::<{ u16_to_u32(R_240_MOHM.as_milliohms()) }, MAX_SAG_CURRENT_CA>(),
        Board::AdvDg40 => current
            .voltage_drop_floor::<{ u16_to_u32(R_260_MOHM.as_milliohms()) }, MAX_SAG_CURRENT_CA>(),
    }
}

const fn ema_step(current: u16, target: u16) -> u16 {
    // Round toward the sample so even a one-decivolt change converges.
    let step = current.abs_diff(target).div_ceil(4);
    if target >= current {
        current + step
    } else {
        current - step
    }
}

impl BatteryEstimator {
    /// Update from terminal pack voltage and signed battery current (centiamps).
    /// Positive current is discharge. Compensation uses `I * R` in tenths of a volt.
    ///
    /// Note: built-in Floatwheel curves (`surfdado/floatwheel` `task.c`) do not
    /// document a rest/discharge rate. Compared against C/32 pseudo-OCV on P42A,
    /// the Floatwheel curve sits `33–98 mV/cell` lower across `10–90%` (`~4–12%`
    /// SoC midband, `~4–6%` at `10–30%`), so full `I * R` compensation modestly
    /// over-corrects by that baseline offset while still dominating live sag at
    /// high current (for example, `240 mV/cell` at `20 A` on `20S` `240 mΩ`).
    pub fn update(
        &mut self,
        board: Board,
        decivolts: Decivolts,
        input_current: CentiampCurrent,
    ) -> BatteryEstimate {
        self.update_with_fallback(board, decivolts, input_current, None)
    }

    /// Update from terminal pack voltage, signed battery current (centiamps),
    /// and an optional VESC-reported battery percentage (`COMM_GET_VALUES_SETUP_SELECTIVE`).
    ///
    /// Always advances the EMA-filtered compensated voltage so fallback
    /// transitions stay smooth. When `vesc_pct` is `Some`, uses it for the
    /// returned percentage and alert state; otherwise falls back to `board`'s
    /// voltage curve.
    pub fn update_with_fallback(
        &mut self,
        board: Board,
        decivolts: Decivolts,
        input_current: CentiampCurrent,
        vesc_pct: Option<Percent>,
    ) -> BatteryEstimate {
        let drop = sag_drop_dv(board, input_current);
        let compensated = decivolts
            .as_decivolt_voltage()
            .as_decivolts()
            .saturating_add(drop.as_decivolts())
            .max(0)
            .cast_unsigned();
        let filtered_dv = match self.filtered_dv {
            None => compensated,
            Some(prev) => ema_step(prev, compensated),
        };
        self.filtered_dv = Some(filtered_dv);
        let percent = match vesc_pct {
            Some(pct) => pct,
            None => Percent::try_new(board.battery(filtered_dv)).unwrap_or(Percent::MAX),
        };
        let alert = if percent.get() <= 5 {
            BatteryAlert::Critical
        } else if percent.get() <= 20 {
            BatteryAlert::Low
        } else {
            BatteryAlert::Normal
        };
        BatteryEstimate {
            percent,
            filtered_dv,
            alert,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn dv(v: u16) -> Decivolts {
        Decivolts::from_wire_i16(i16::try_from(v).unwrap()).unwrap()
    }
    fn ca(v: i32) -> CentiampCurrent {
        CentiampCurrent::from_centiamps(v)
    }
    #[test]
    fn battery_soc_is_one_byte_and_handles_unknown_alerts_and_full() {
        assert_eq!(core::mem::size_of::<BatterySoc>(), 1);
        let mut soc = BatterySoc::default();
        assert!(!soc.is_known());
        assert_eq!(soc.percent(), None);
        assert!(!soc.is_full());
        assert_eq!(soc.alert(), BatteryAlert::Normal);

        soc.observe(Percent::try_new(5).unwrap());
        assert!(soc.is_known());
        assert_eq!(soc.percent().map(Percent::get), Some(5));
        assert_eq!(soc.alert(), BatteryAlert::Critical);
        assert!(!soc.is_full());

        soc.observe(Percent::try_new(20).unwrap());
        assert_eq!(soc.alert(), BatteryAlert::Low);

        soc.observe(Percent::try_new(98).unwrap());
        assert_eq!(soc.alert(), BatteryAlert::Normal);
        assert!(!soc.is_full());

        soc.observe(Percent::try_new(99).unwrap());
        assert!(soc.is_full());
    }

    #[test]
    fn filter_smooths_and_compensates_discharge_sag() {
        let mut e = BatteryEstimator::default();
        let first = e.update(Board::PintV, dv(600), CentiampCurrent::ZERO);
        let under_load = e.update(Board::PintV, dv(580), ca(1000));
        assert!(under_load.filtered_dv > 580);
        assert!(under_load.filtered_dv < first.filtered_dv);
    }
    #[test]
    fn pack_resistance_and_sag_bounds_match_signed_currents() {
        assert_eq!(pack_resistance(Board::PintV).as_milliohms(), 180);
        assert_eq!(pack_resistance(Board::Xrv).as_milliohms(), 180);
        assert_eq!(pack_resistance(Board::Gtv).as_milliohms(), 220);
        assert_eq!(pack_resistance(Board::AdvP42a).as_milliohms(), 240);
        assert_eq!(pack_resistance(Board::AdvDg40).as_milliohms(), 260);
        assert_eq!(pack_resistance(Board::Adv2).as_milliohms(), 180);
        assert_eq!(pack_resistance(Board::Atom).as_milliohms(), 180);

        let discharge_50a = BatteryEstimator::default()
            .update(Board::AdvDg40, dv(600), ca(5_000))
            .filtered_dv;
        let discharge_200a = BatteryEstimator::default()
            .update(Board::AdvDg40, dv(600), ca(20_000))
            .filtered_dv;
        let discharge_clamped = BatteryEstimator::default()
            .update(Board::AdvDg40, dv(600), ca(i32::MAX))
            .filtered_dv;
        assert_eq!(discharge_50a, 730);
        assert_eq!(discharge_200a, 1_120);
        assert_eq!(discharge_clamped, 1_120);

        let regen_clamped = BatteryEstimator::default()
            .update(Board::AdvDg40, dv(600), ca(i32::MIN))
            .filtered_dv;
        assert_eq!(regen_clamped, 80);
        assert_eq!(
            BatteryEstimator::default()
                .update(Board::AdvDg40, dv(10), ca(i32::MIN))
                .filtered_dv,
            0
        );
    }

    #[test]
    fn update_with_fallback_prefers_vesc_percent_and_keeps_filtering() {
        let mut with_vesc = BatteryEstimator::default();
        let mut curve_only = BatteryEstimator::default();
        let pct_15 = Percent::try_new(15).unwrap();

        let est = with_vesc.update_with_fallback(Board::PintV, dv(600), ca(1_000), Some(pct_15));
        let expected_curve = curve_only.update(Board::PintV, dv(600), ca(1_000));
        assert_eq!(est.percent, pct_15);
        assert_eq!(est.alert, BatteryAlert::Low);
        assert_eq!(est.filtered_dv, expected_curve.filtered_dv);

        let back_to_curve = with_vesc.update_with_fallback(Board::PintV, dv(600), ca(1_000), None);
        let expected_next = curve_only.update(Board::PintV, dv(600), ca(1_000));
        assert_eq!(back_to_curve, expected_next);

        let critical = with_vesc.update_with_fallback(
            Board::PintV,
            dv(600),
            CentiampCurrent::ZERO,
            Some(Percent::try_new(5).unwrap()),
        );
        assert_eq!(critical.alert, BatteryAlert::Critical);
    }
    #[test]
    fn alert_thresholds_follow_filtered_state_of_charge() {
        let mut e = BatteryEstimator::default();
        let result = e.update(Board::PintV, dv(460), CentiampCurrent::ZERO);
        assert!(result.percent.get() <= 5);
        assert_eq!(result.alert, BatteryAlert::Critical);
    }

    #[test]
    fn filter_converges_symmetrically_in_both_directions() {
        for delta in 0..=8 {
            let mut up = BatteryEstimator::default();
            let mut down = BatteryEstimator::default();
            let sample = |filter: &mut BatteryEstimator, value| {
                filter
                    .update(Board::PintV, dv(value), CentiampCurrent::ZERO)
                    .filtered_dv
            };
            sample(&mut up, 600);
            sample(&mut down, 600);
            for remaining in (0..=delta).rev() {
                let rise = sample(&mut up, 600 + delta) - 600;
                let fall = 600 - sample(&mut down, 600 - delta);
                assert_eq!(rise, fall);
                assert!(rise <= delta);
                if remaining == 0 {
                    assert_eq!(rise, delta);
                }
            }
        }
        assert_eq!(ema_step(0, u16::MAX), 16_384);
        assert_eq!(ema_step(u16::MAX, 0), u16::MAX - 16_384);
    }

    #[cfg(not(target_arch = "arm"))]
    mod properties;
}
