//! Fixed point battery percentage and load sag estimate.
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
        for value in upper_mv {
            if !(3000..=5000).contains(&value) || value <= previous {
                return None;
            }
            previous = value;
        }
        Some(Self { series, upper_mv })
    }

    /// Serialize into a compact representation (21 bytes, within the 24 byte budget).
    pub fn encode_into(&self, out: &mut [u8; Self::SERIALIZED_LEN]) {
        out[0] = self.series;
        let mut i = 0;
        while i < 10 {
            let bytes = self.upper_mv[i].to_be_bytes();
            out[1 + i * 2] = bytes[0];
            out[2 + i * 2] = bytes[1];
            i += 1;
        }
    }

    /// Decode and validate a custom curve.
    #[must_use]
    pub fn decode(raw: &[u8; Self::SERIALIZED_LEN]) -> Option<Self> {
        let mut upper_mv = [0; 10];
        let mut i = 0;
        while i < 10 {
            upper_mv[i] = u16::from_be_bytes([raw[1 + i * 2], raw[2 + i * 2]]);
            i += 1;
        }
        Self::try_new(raw[0], upper_mv)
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

const fn series_and_resistance(board: Board) -> (u8, u16) {
    match board {
        Board::PintV | Board::Xrv => (15, 180),
        Board::Gtv => (18, 220),
        Board::AdvP42a => (20, 240),
        Board::AdvDg40 => (20, 260),
        Board::Adv2 => (20, 180),
    }
}

fn cell_mv(dv: u16, series: u8) -> u32 {
    let d = u32::from(dv);
    match series {
        15 => (d * 6_827) >> 10,
        18 => (d * 5_689) >> 10,
        _ => d * 5,
    }
}

fn percent(series: u8, curve: &[u16; 10], dv: u16) -> u8 {
    let mv = cell_mv(dv, series);
    let mut low = 3000u32;
    let mut pct = 0u8;
    let mut i = 0;
    while i < 10 {
        let high = u32::from(curve[i]);
        if mv < high {
            let span = high.saturating_sub(low);
            let mut amount = mv.saturating_sub(low) * 10;
            while amount >= span {
                amount -= span;
                pct += 1;
            }
            return pct;
        }
        low = high;
        pct += 10;
        i += 1;
    }
    100
}

impl BatteryEstimator {
    /// Update from terminal pack voltage and signed battery current (centiamps).
    /// Positive current is discharge. Compensation uses `I * R` in tenths of a volt.
    pub fn update(
        &mut self,
        board: Board,
        decivolts: Decivolts,
        input_centiamps: i32,
        custom_curve: Option<&CustomCurve>,
    ) -> BatteryEstimate {
        let (_board_series, resistance_milliohms) = series_and_resistance(board);
        let magnitude = input_centiamps.unsigned_abs().min(5000);
        let product = magnitude * u32::from(resistance_milliohms);
        // Fixed-point `product / 10_000` without triggering LLVM loop-to-div idiom recognition.
        // `(1 << 22) / 10_000 = 419.4304`; `product <= 1_300_000`, so `(product >> 4) <= 81_250`,
        // `81_250 * 419 = 34_043_750` fits easily in `u32`.
        let drop = u16::try_from((((product >> 4) * 419) >> 18).min(150)).unwrap_or(150);
        let terminal = decivolts.get();
        let compensated = if input_centiamps >= 0 {
            terminal.saturating_add(drop)
        } else {
            terminal.saturating_sub(drop)
        };
        self.filtered_dv = Some(match self.filtered_dv {
            None => compensated,
            Some(filtered_dv) => {
                let old = i32::from(filtered_dv);
                let delta = i32::from(compensated) - old;
                u16::try_from((old + (delta >> 2)).clamp(0, i32::from(u16::MAX)))
                    .unwrap_or(u16::MAX)
            }
        });
        let filtered_dv = self.filtered_dv.unwrap_or(compensated);
        let pct = match custom_curve {
            Some(c) => percent(c.series, &c.upper_mv, filtered_dv),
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
        let first = e.update(Board::PintV, dv(600), 0, None);
        let under_load = e.update(Board::PintV, dv(580), 1000, None);
        assert!(under_load.filtered_dv > 580);
        assert!(under_load.filtered_dv < first.filtered_dv);
    }
    #[test]
    fn custom_curve_and_alert_thresholds_are_used() {
        let curve = CustomCurve::try_new(
            15,
            [3200, 3300, 3400, 3500, 3600, 3700, 3800, 3900, 4000, 4200],
        )
        .unwrap();
        let mut e = BatteryEstimator::default();
        let result = e.update(Board::PintV, dv(460), 0, Some(&curve));
        assert_eq!(result.percent.get(), 3);
        assert_eq!(result.alert, BatteryAlert::Critical);
    }
}
