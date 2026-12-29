//! Read-only charger sensing, filtering, and Refloat charging telemetry.
#![forbid(unsafe_code)]

use lcm_core::{Percent, encode_charge};

/// Number of ticks between unchanged charging reports (~1.5 s, well inside Refloat's 5 s timeout).
pub const CHARGE_REPORT_PERIOD_TICKS: u8 = 20;
/// Shift used by the power-of-two ADC exponential moving average.
pub const ADC_EMA_SHIFT: u8 = 3;

/// Charger interpretation and fixed-point calibration for one board profile.
///
/// Charge sensing inputs are only read. This type has no output or pin-control
/// API and cannot control the PC5 charge MOSFET.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ChargeConfig {
    /// ADC threshold that indicates charger present (or below threshold when active-low).
    charging_threshold_adc: u16,
    /// Whether the charger sense is asserted below `charging_threshold_adc` (ADV2 BMS signal).
    charge_active_low: bool,
    /// Empty-pack ADC calibration point.
    batt_empty_adc: u16,
    /// Full-pack ADC calibration point.
    batt_full_adc: u16,
    /// Charge ADC to decivolts fixed point, with 8 fractional bits.
    charge_deci_per_adc_q8: u16,
    /// Current ADC zero point; current is zero at this reading.
    current_zero_adc: u16,
    /// Current milliamp change for 256 ADC counts.
    current_ma_per_adc_q8: i16,
}

impl ChargeConfig {
    /// Validate charger calibration, rejecting reversed or equal battery endpoints.
    #[must_use]
    pub const fn try_new(
        charging_threshold_adc: u16,
        charge_active_low: bool,
        batt_empty_adc: u16,
        batt_full_adc: u16,
        charge_deci_per_adc_q8: u16,
        current_zero_adc: u16,
        current_ma_per_adc_q8: i16,
    ) -> Option<Self> {
        if batt_full_adc <= batt_empty_adc {
            return None;
        }
        Some(Self {
            charging_threshold_adc,
            charge_active_low,
            batt_empty_adc,
            batt_full_adc,
            charge_deci_per_adc_q8,
            current_zero_adc,
            current_ma_per_adc_q8,
        })
    }
    /// Return an ADV-family analog-voltage sense profile (40 V threshold).
    #[must_use]
    pub const fn adv_analog() -> Self {
        Self::try_new(1_556, false, 0, 4_095, 66, 2_048, -2_063).unwrap()
    }
    /// Return an ADV2 profile where `PD2` (`ADC_Channel_4`) is an active-low BMS charger
    /// signal (`3.3 V / 4096 * 10 dV/V * 256 ≈ 2.06` -> Q8 factor `2`, ~3.0 V threshold).
    #[must_use]
    pub const fn adv2_bms() -> Self {
        Self::try_new(3_722, true, 0, 4_095, 2, 2_048, 0).unwrap()
    }
}

impl Default for ChargeConfig {
    fn default() -> Self {
        Self::adv_analog()
    }
}

/// Filtered charger status.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ChargeState {
    /// Charger not detected.
    #[default]
    NotCharging,
    /// Charger active and estimated battery state of charge.
    Charging {
        /// Estimated state of charge, 0..=100 percent.
        percent: Percent,
        /// Signed estimated charging current in milliamps.
        current_ma: i16,
    },
    /// Charger remains connected and the calibrated pack reading is full.
    Charged,
}

/// State and optional sealed Refloat charge notification from one ADC sample.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ChargeSample {
    /// Current classified charge state.
    pub state: ChargeState,
    /// Filtered charger sense ADC reading.
    pub charge_adc: u16,
    /// Filtered battery ADC reading.
    pub batt_adc: u16,
    /// Sealed `COMMAND_CHARGING_STATE` frame when state changed or refresh is due.
    pub report: Option<[u8; 14]>,
}

/// Stateful ADC filter and charger classifier; it performs no hardware writes.
#[derive(Clone, Copy, Debug)]
pub struct ChargeMonitor {
    config: ChargeConfig,
    filtered: Option<(u16, u16)>,
    state: ChargeState,
    report_ticks: u8,
    report_pending: bool,
}

impl ChargeMonitor {
    /// Create an uninitialized monitor using board-specific calibration.
    #[must_use]
    pub const fn new(config: ChargeConfig) -> Self {
        Self {
            config,
            filtered: None,
            state: ChargeState::NotCharging,
            report_ticks: 0,
            report_pending: true,
        }
    }
    /// Return the current classified state.
    #[must_use]
    pub const fn state(&self) -> ChargeState {
        self.state
    }
    /// Return the filtered charger ADC value.
    #[must_use]
    pub const fn filtered_charge_adc(&self) -> u16 {
        match self.filtered {
            Some((charge, _)) => charge,
            None => 0,
        }
    }
    /// Return the filtered battery ADC value.
    #[must_use]
    pub const fn filtered_batt_adc(&self) -> u16 {
        match self.filtered {
            Some((_, batt)) => batt,
            None => 0,
        }
    }

    /// Filter both 12-bit inputs and optionally encode a state-change/periodic report.
    pub fn sample(&mut self, charge_adc: u16, batt_adc: u16) -> ChargeSample {
        let charge_adc = charge_adc.min(4_095);
        let batt_adc = batt_adc.min(4_095);
        let (charge_filtered, batt_filtered) = match self.filtered {
            None => (charge_adc, batt_adc),
            Some((charge, batt)) => (ema(charge, charge_adc), ema(batt, batt_adc)),
        };
        self.filtered = Some((charge_filtered, batt_filtered));
        let present = if self.config.charge_active_low {
            charge_filtered < self.config.charging_threshold_adc
        } else {
            charge_filtered >= self.config.charging_threshold_adc
        };
        let percent = battery_percent(
            batt_filtered,
            self.config.batt_empty_adc,
            self.config.batt_full_adc,
        );
        let current_ma = current_ma(
            charge_filtered,
            self.config.current_zero_adc,
            self.config.current_ma_per_adc_q8,
        );
        let next = if !present {
            ChargeState::NotCharging
        } else if percent.get() >= 99 {
            ChargeState::Charged
        } else {
            ChargeState::Charging {
                percent,
                current_ma,
            }
        };
        let changed = charge_mode(next) != charge_mode(self.state);
        self.state = next;
        self.report_ticks = self.report_ticks.saturating_add(1);
        let due = self.report_pending || changed || self.report_ticks >= CHARGE_REPORT_PERIOD_TICKS;
        let report = if due {
            self.report_ticks = 0;
            self.report_pending = false;
            let decivolts = adc_scaled(charge_filtered, self.config.charge_deci_per_adc_q8);
            let deciamps = divide_by_100(current_ma);
            let active = match next {
                ChargeState::Charging { .. } | ChargeState::Charged => true,
                ChargeState::NotCharging => false,
            };
            Some(encode_charge(active, decivolts, deciamps))
        } else {
            None
        };
        ChargeSample {
            state: next,
            charge_adc: charge_filtered,
            batt_adc: batt_filtered,
            report,
        }
    }
}

fn charge_mode(state: ChargeState) -> u8 {
    match state {
        ChargeState::NotCharging => 0,
        ChargeState::Charging { .. } => 1,
        ChargeState::Charged => 2,
    }
}

fn divide_by_100(value: i16) -> i16 {
    let magnitude = value.unsigned_abs();
    let quotient = i16::try_from((u32::from(magnitude) * 5_243) >> 19).unwrap_or(i16::MAX);
    if value < 0 { -quotient } else { quotient }
}

#[inline]
fn ema(filtered: u16, sample: u16) -> u16 {
    if sample >= filtered {
        filtered + ((sample - filtered) >> ADC_EMA_SHIFT)
    } else {
        filtered - ((filtered - sample) >> ADC_EMA_SHIFT)
    }
}

fn battery_percent(adc: u16, empty: u16, full: u16) -> Percent {
    if full <= empty {
        return Percent::try_new(0).unwrap();
    }
    if adc <= empty {
        return Percent::try_new(0).unwrap();
    }
    if adc >= full {
        return Percent::MAX;
    }
    let span = u32::from(full - empty);
    let progress = u32::from(adc - empty) * 100;
    let mut low = 0_u8;
    let mut high = 100_u8;
    while low < high {
        let mid = low + ((high - low + 1) >> 1);
        if span * u32::from(mid) <= progress {
            low = mid;
        } else {
            high = mid - 1;
        }
    }
    Percent::try_new(low).unwrap_or(Percent::MAX)
}

fn adc_scaled(adc: u16, q8: u16) -> i16 {
    let value = (u32::from(adc) * u32::from(q8)) >> 8;
    i16::try_from(value).unwrap_or(i16::MAX)
}

fn current_ma(adc: u16, zero: u16, per_adc_q8: i16) -> i16 {
    let delta = i32::from(adc) - i32::from(zero);
    let scaled = (delta * i32::from(per_adc_q8)) >> 8;
    i16::try_from(scaled).unwrap_or(if scaled < 0 { i16::MIN } else { i16::MAX })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn first_sample_initializes_filter_then_ema_smooths() {
        let mut m = ChargeMonitor::new(ChargeConfig::default());
        assert_eq!(m.sample(0, 1_000).batt_adc, 1_000);
        assert_eq!(m.sample(0, 1_800).batt_adc, 1_100);
    }
    #[test]
    fn adc_inputs_are_clamped_to_12_bits() {
        let mut m = ChargeMonitor::new(ChargeConfig::default());
        let s = m.sample(u16::MAX, u16::MAX);
        assert_eq!(s.charge_adc, 4_095);
        assert_eq!(s.batt_adc, 4_095);
    }
    #[test]
    fn analog_and_adv2_active_low_detection_are_distinct() {
        let mut analog = ChargeMonitor::new(ChargeConfig::adv_analog());
        assert!(matches!(
            analog.sample(1_600, 1_000).state,
            ChargeState::Charging { .. }
        ));
        let mut adv2 = ChargeMonitor::new(ChargeConfig::adv2_bms());
        let adv2_sample = adv2.sample(3_000, 1_000);
        assert!(matches!(adv2_sample.state, ChargeState::Charging { .. }));
        // 3000 counts * 3.3V / 4096 = ~2.4 V -> 23 dV (not 246 dV).
        let report = adv2_sample.report.unwrap();
        let decivolts = i16::from_be_bytes([report[7], report[8]]);
        assert!(
            (20..=26).contains(&decivolts),
            "unexpected ADV2 dV: {decivolts}"
        );
        for _ in 0..32 {
            let _ = adv2.sample(4_000, 1_000);
        }
        assert_eq!(adv2.state(), ChargeState::NotCharging);
    }
    #[test]
    fn full_pack_with_connected_charger_is_charged() {
        let mut m = ChargeMonitor::new(
            ChargeConfig::try_new(1_556, false, 0, 1_000, 66, 2_048, -2_063).unwrap(),
        );
        let sample = m.sample(1_600, 1_000);
        assert_eq!(sample.state, ChargeState::Charged);
        // Keep Refloat's charging engagement interlock asserted while plugged in at full charge.
        assert_eq!(sample.report.unwrap()[6], 1);
    }
    #[test]
    fn report_occurs_on_change_and_periodically() {
        let mut m = ChargeMonitor::new(ChargeConfig::default());
        assert!(m.sample(0, 1_000).report.is_some());
        let mut changed_report = false;
        for _ in 0..CHARGE_REPORT_PERIOD_TICKS {
            if m.sample(1_600, 1_000).report.is_some() {
                changed_report = true;
                break;
            }
        }
        assert!(changed_report);
        let periodic_reports = (0..CHARGE_REPORT_PERIOD_TICKS)
            .filter(|_| m.sample(1_600, 1_000).report.is_some())
            .count();
        assert_eq!(periodic_reports, 1);
    }
    #[test]
    fn charge_report_is_sealed_wire_frame() {
        let mut m = ChargeMonitor::new(ChargeConfig::default());
        let frame = m.sample(1_600, 1_000).report.unwrap();
        assert_eq!(frame.len(), 14);
        assert_eq!(frame[5], 151);
        assert_eq!(frame[6], 1);
    }
    #[test]
    fn calibration_and_soc_bounds_are_saturated() {
        assert_eq!(battery_percent(0, 100, 900), Percent::try_new(0).unwrap());
        assert_eq!(battery_percent(900, 100, 900), Percent::MAX);
        assert_eq!(battery_percent(900, 900, 100), Percent::try_new(0).unwrap());
        assert_eq!(adc_scaled(4_095, u16::MAX), i16::MAX);
    }
}
