//! Fixed point battery percentage and load sag estimate.

use vesc_protocol::{BeReader, BeWriter};
use vesc_units::{CentiampCurrent, MilliohmResistance};

use crate::{Board, Decivolts, Percent};

/// Battery alert state for display and animation policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BatteryAlert {
    /// Above the low battery threshold.
    Normal,
    /// At or below 20 percent.
    Low,
    /// At or below 5 percent; callers may pulse this alert regardless of animation.
    Critical,
}

/// Optional ten interval battery curve. `upper_mv` contains cell millivolts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CustomCurve {
    /// Number of series cells.
    series: u8,
    /// Upper cell millivolts for the 10, 20, ... 100 percent points.
    upper_mv: [u16; 10],
}

impl CustomCurve {
    /// Wire size: series byte followed by ten big-endian 16-bit values.
    pub const SERIALIZED_LEN: usize = 21;

    /// Construct a custom battery curve for a supported pack series count.
    #[must_use]
    pub fn try_new(series: u8, upper_mv: [u16; 10]) -> Option<Self> {
        match series {
            15 | 18 | 20 => {}
            _ => return None,
        }
        let mut previous = 3000;
        for &value in &upper_mv {
            if !(3000..=5000).contains(&value) || value <= previous {
                return None;
            }
            previous = value;
        }
        Some(Self { series, upper_mv })
    }

    /// Serialize into a compact representation (21 bytes, within the 24 byte budget).
    pub fn encode_into(&self, out: &mut [u8; Self::SERIALIZED_LEN]) {
        let mut writer = BeWriter::new(out);
        let _ = writer.write_u8(self.series);
        for mv in self.upper_mv {
            let _ = writer.write_u16(mv);
        }
    }

    /// Decode and validate a custom curve.
    #[must_use]
    pub fn decode(raw: &[u8; Self::SERIALIZED_LEN]) -> Option<Self> {
        let mut reader = BeReader::new(raw);
        let series = reader.read_u8().ok()?;
        let mut upper_mv = [0; 10];
        for point in &mut upper_mv {
            *point = reader.read_u16().ok()?;
        }
        Self::try_new(series, upper_mv)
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

const MAX_SAG_CURRENT_CA: u32 = 5_000;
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
        Board::PintV | Board::Xrv | Board::Adv2 => R_180_MOHM,
        Board::Gtv => R_220_MOHM,
        Board::AdvP42a => R_240_MOHM,
        Board::AdvDg40 => R_260_MOHM,
    }
}

#[inline]
const fn sag_drop_mag_dv(board: Board, current: CentiampCurrent) -> u16 {
    // Compile-time reduced ratios (`9/500`, `11/500`, `3/125`, `13/500`) stay
    // well below 150 dV at 50 A while avoiding the general `u32 / 10_000` path.
    let mag = current.abs_clamped::<MAX_SAG_CURRENT_CA>();
    let dv = match board {
        Board::PintV | Board::Xrv | Board::Adv2 => {
            mag.scale_ratio_floor::<{ u16_to_u32(R_180_MOHM.as_milliohms()) }, 10_000>()
        }
        Board::Gtv => mag.scale_ratio_floor::<{ u16_to_u32(R_220_MOHM.as_milliohms()) }, 10_000>(),
        Board::AdvP42a => {
            mag.scale_ratio_floor::<{ u16_to_u32(R_240_MOHM.as_milliohms()) }, 10_000>()
        }
        Board::AdvDg40 => {
            mag.scale_ratio_floor::<{ u16_to_u32(R_260_MOHM.as_milliohms()) }, 10_000>()
        }
    };
    let [lo, hi, _, _] = dv.to_le_bytes();
    u16::from_le_bytes([lo, hi])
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
        custom_curve: Option<&CustomCurve>,
    ) -> BatteryEstimate {
        let drop = sag_drop_mag_dv(board, input_current);
        let terminal = decivolts
            .as_decivolt_voltage()
            .as_decivolts()
            .cast_unsigned();
        let compensated = if input_current.is_negative() {
            terminal.saturating_sub(drop)
        } else {
            terminal.saturating_add(drop)
        };
        let filtered_dv = match self.filtered_dv {
            None => compensated,
            Some(prev) => ema_step(prev, compensated),
        };
        self.filtered_dv = Some(filtered_dv);
        let pct = match custom_curve {
            Some(c) => crate::percent_from_curve(c.series, &c.upper_mv, filtered_dv),
            None => board.battery(filtered_dv),
        };
        let alert = if pct <= 5 {
            BatteryAlert::Critical
        } else if pct <= 20 {
            BatteryAlert::Low
        } else {
            BatteryAlert::Normal
        };
        BatteryEstimate {
            percent: Percent::try_new(pct).unwrap_or(Percent::MAX),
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
    fn custom_curve_roundtrips_and_rejects_bad_order() {
        let curve = CustomCurve::try_new(
            15,
            [3292, 3459, 3559, 3655, 3745, 3821, 3895, 4015, 4064, 4200],
        )
        .unwrap();
        let mut raw = [0; CustomCurve::SERIALIZED_LEN];
        curve.encode_into(&mut raw);
        assert_eq!(CustomCurve::decode(&raw), Some(curve));
        raw[4] = 0;
        raw[5] = 1;
        assert_eq!(CustomCurve::decode(&raw), None);
        assert!(
            CustomCurve::try_new(
                16,
                [3200, 3300, 3400, 3500, 3600, 3700, 3800, 3900, 4000, 4200]
            )
            .is_none()
        );
        assert!(
            CustomCurve::try_new(
                20,
                [3200, 3300, 3400, 3500, 3600, 3700, 3800, 3900, 4000, 5001]
            )
            .is_none()
        );
    }
    #[test]
    fn filter_smooths_and_compensates_discharge_sag() {
        let mut e = BatteryEstimator::default();
        let first = e.update(Board::PintV, dv(600), CentiampCurrent::ZERO, None);
        let under_load = e.update(Board::PintV, dv(580), ca(1000), None);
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

        let discharge_50a = BatteryEstimator::default()
            .update(Board::AdvDg40, dv(600), ca(5_000), None)
            .filtered_dv;
        let discharge_clamped = BatteryEstimator::default()
            .update(Board::AdvDg40, dv(600), ca(i32::MAX), None)
            .filtered_dv;
        assert_eq!(discharge_50a, 730);
        assert_eq!(discharge_clamped, 730);

        let regen_clamped = BatteryEstimator::default()
            .update(Board::AdvDg40, dv(600), ca(i32::MIN), None)
            .filtered_dv;
        assert_eq!(regen_clamped, 470);
        assert_eq!(
            BatteryEstimator::default()
                .update(Board::AdvDg40, dv(10), ca(i32::MIN), None)
                .filtered_dv,
            0
        );
    }
    #[test]
    fn custom_curve_and_alert_thresholds_are_used() {
        let curve = CustomCurve::try_new(
            15,
            [3200, 3300, 3400, 3500, 3600, 3700, 3800, 3900, 4000, 4200],
        )
        .unwrap();
        let mut e = BatteryEstimator::default();
        let result = e.update(Board::PintV, dv(460), CentiampCurrent::ZERO, Some(&curve));
        assert_eq!(result.percent.get(), 3);
        assert_eq!(result.alert, BatteryAlert::Critical);
    }

    #[test]
    fn filter_converges_symmetrically_in_both_directions() {
        for delta in 0..=8 {
            let mut up = BatteryEstimator::default();
            let mut down = BatteryEstimator::default();
            let sample = |filter: &mut BatteryEstimator, value| {
                filter
                    .update(Board::PintV, dv(value), CentiampCurrent::ZERO, None)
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
}
