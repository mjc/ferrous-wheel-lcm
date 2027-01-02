//! Polled single-conversion `ADC1` driver for HK32F030MF4P6.
//!
//! Uses synchronous `PCLK / 4` (8 MHz at 32 MHz `PCLK`), right-aligned 12-bit
//! single conversion mode, and the longest 239.5-cycle sample time
//! (`SMPR_239_5_CYCLES`). Both calibration and conversion polls are bounded so
//! hardware stalls never hang the MCU.

use super::mmio::{read, write};
use crate::regs::{ADC1_BASE, adc1};

/// Upper bound on status polling iterations (~1.6–2.5 ms at 32 MHz `HCLK`,
/// >50x above the ~32 µs 239.5-cycle conversion and ~11 µs calibration times).
///
/// Chosen as a power of two so Thumb-1 loads it with `movs` + `lsls` instead
/// of a literal-pool word.
const POLL_LIMIT: u32 = 1 << 14;

/// Analog input channels wired on HK32F030MF4P6 TSSOP-20 LCM boards.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum AdcChannel {
    /// Channel 2 (`PC4` / `AIN2`): footpad sensor 1.
    Footpad1 = 2,
    /// Channel 3 (`PD3` / `AIN3`): footpad sensor 2.
    Footpad2 = 3,
    /// Channel 4 (`PD2` / `AIN4`): charge-port sense divider.
    ChargeSense = 4,
}

impl AdcChannel {
    /// Return the single-channel `ADC_CHSELR` bitmask for this input.
    #[inline]
    #[must_use]
    pub const fn chselr_bit(self) -> u32 {
        let bit = match self {
            Self::Footpad1 => 2,
            Self::Footpad2 => 3,
            Self::ChargeSense => const { adc1::CHSEL_4.trailing_zeros() },
        };
        1u32 << bit
    }
}

/// Zero-sized capability proving `ADC1` is clocked, calibrated, and enabled.
///
/// Apps should obtain this handle via
/// [`BootPeripherals::start_pwm_977hz_and_adc1`](super::clock::BootPeripherals::start_pwm_977hz_and_adc1).
#[derive(Debug)]
pub struct Adc1 {
    _private: (),
}

const _: () = {
    assert!(core::mem::size_of::<Adc1>() == 0);
};

unsafe fn poll_until(addr: u32, mask: u32, target: u32) -> bool {
    let mut remaining = POLL_LIMIT;
    loop {
        // SAFETY: caller guarantees `addr` is a valid readable `ADC1` register.
        if unsafe { read(addr) } & mask == target {
            return true;
        }
        remaining -= 1;
        if remaining == 0 {
            return false;
        }
    }
}

impl Adc1 {
    pub(crate) fn init_clocked() -> Self {
        #[expect(
            clippy::multiple_unsafe_ops_per_block,
            reason = "atomic ADC1 calibrate-and-enable hardware register sequence"
        )]
        // SAFETY: caller enabled `ADC1EN`; configures `ADC1` before `ADEN`,
        // calibrates, clears `ADRDY`, and enables the converter.
        unsafe {
            write(ADC1_BASE + adc1::CFGR2, adc1::CFGR2_CKMODE_PCLK_DIV4);
            write(ADC1_BASE + adc1::CFGR1, 0);
            write(ADC1_BASE + adc1::SMPR, adc1::SMPR_239_5_CYCLES);
            write(ADC1_BASE + adc1::CR, adc1::CR_ADCAL);
            let _ = poll_until(ADC1_BASE + adc1::CR, adc1::CR_ADCAL, 0);
            write(ADC1_BASE + adc1::ISR, adc1::ISR_ADRDY);
            write(ADC1_BASE + adc1::CR, adc1::CR_ADEN);
            let _ = poll_until(ADC1_BASE + adc1::ISR, adc1::ISR_ADRDY, adc1::ISR_ADRDY);
        }
        Self { _private: () }
    }

    /// Perform a single polled conversion on `channel` and return the 12-bit
    /// result (`0..=4095`), or `None` if `ISR.EOC` does not assert within the
    /// bounded poll window.
    #[must_use]
    pub fn read_raw(&self, channel: AdcChannel) -> Option<u16> {
        #[expect(
            clippy::multiple_unsafe_ops_per_block,
            reason = "single polled ADC1 conversion sequence"
        )]
        // SAFETY: `ADC1` is clocked, calibrated, and enabled by `Adc1::init_clocked`.
        unsafe {
            write(ADC1_BASE + adc1::CHSELR, channel.chselr_bit());
            write(ADC1_BASE + adc1::ISR, adc1::ISR_EOC);
            write(ADC1_BASE + adc1::CR, adc1::CR_ADSTART);
            if !poll_until(ADC1_BASE + adc1::ISR, adc1::ISR_EOC, adc1::ISR_EOC) {
                return None;
            }
            let [b0, b1, ..] = (read(ADC1_BASE + adc1::DR) & adc1::DR_DATA_MASK).to_le_bytes();
            Some(u16::from_le_bytes([b0, b1]))
        }
    }
}

/// [`Millivolts::MAX`] widened for the `u32` conversion arithmetic.
const REFERENCE_MV: u32 = {
    let [lo, hi] = Millivolts::MAX.to_le_bytes();
    u32::from_le_bytes([lo, hi, 0, 0])
};

/// Convert raw 12-bit ADC counts to millivolts assuming a 3300 mV reference:
/// `(counts * 3300) >> 12` (integer-only, zero division).
#[inline]
#[must_use]
pub const fn counts_to_mv(counts: u16) -> u16 {
    let [lo, hi] = counts.to_le_bytes();
    let mv = (u32::from_le_bytes([lo, hi, 0, 0]) * REFERENCE_MV) >> 12;
    let [b0, b1, ..] = mv.to_le_bytes();
    u16::from_le_bytes([b0, b1])
}

/// Validated millivolt threshold for the 3.3 V ADC reference.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Millivolts(u16);

impl Millivolts {
    /// Maximum value representable by the ADC reference.
    pub const MAX: u16 = 3_300;

    /// Construct a compile-time millivolt threshold.
    ///
    /// # Panics
    ///
    /// Panics if `mv` exceeds 3300.
    #[must_use]
    pub const fn new(mv: u16) -> Self {
        assert!(mv <= Self::MAX, "ADC threshold must be in 0..=3300 mV");
        Self(mv)
    }

    /// Raw millivolt value.
    #[must_use]
    pub const fn get(self) -> u16 {
        self.0
    }
}

/// Convert a validated millivolt threshold (`0..=3300 mV`) into 12-bit ADC
/// counts at compile time (`ceil(mv * 4096 / 3300)`).
#[inline]
#[must_use]
pub const fn mv_to_counts(mv: Millivolts) -> u16 {
    let mv = mv.get();
    let [lo, hi] = mv.to_le_bytes();
    let num = u32::from_le_bytes([lo, hi, 0, 0]) << 12;
    let counts = if mv == Millivolts::MAX {
        adc1::DR_DATA_MASK
    } else {
        num.div_ceil(REFERENCE_MV)
    };
    let [b0, b1, ..] = counts.to_le_bytes();
    u16::from_le_bytes([b0, b1])
}

const _: () = {
    assert!(mv_to_counts(Millivolts::new(0)) == 0);
    assert!(mv_to_counts(Millivolts::new(2_500)) == 3_104);
    assert!(counts_to_mv(3_103) < 2_500);
    assert!(counts_to_mv(3_104) >= 2_500);
    assert!(mv_to_counts(Millivolts::new(3_000)) == 3_724);
    assert!(counts_to_mv(3_723) < 3_000);
    assert!(counts_to_mv(3_724) >= 3_000);
    assert!(mv_to_counts(Millivolts::new(3_300)) == 4_095);
};
