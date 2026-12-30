//! Polled single-conversion `ADC1` driver for HK32F030MF4P6.
//!
//! Uses synchronous `PCLK / 4` (8 MHz at 32 MHz `PCLK`), right-aligned 12-bit
//! single conversion mode, and the longest 239.5-cycle sample time
//! (`SMPR_239_5_CYCLES`). Both calibration and conversion polls are bounded so
//! hardware stalls never hang the MCU.

use super::mmio::{modify, read, write};
use crate::regs::{ADC1_BASE, RCC_BASE, adc1, rcc};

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
        match self {
            Self::Footpad1 => adc1::CHSEL_2,
            Self::Footpad2 => adc1::CHSEL_3,
            Self::ChargeSense => adc1::CHSEL_4,
        }
    }
}

/// Zero-sized capability proving `ADC1` is clocked, calibrated, and enabled.
///
/// Apps should obtain this handle via
/// [`BootPeripherals::start_adc1`](super::clock::BootPeripherals::start_adc1).
#[derive(Debug)]
pub struct Adc1 {
    _private: (),
}

const _: () = {
    assert!(core::mem::size_of::<Adc1>() == 0);
};

#[inline(never)]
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
    /// Enable `RCC_APB2ENR.ADCEN`, configure `ADC1` for synchronous `PCLK / 4`
    /// single-conversion 12-bit right-aligned mode with 239.5-cycle sampling,
    /// run calibration, and enable the converter.
    ///
    /// Both `ADCAL` and `ADRDY` wait loops are bounded by `POLL_LIMIT` so a
    /// stalled peripheral cannot hang firmware.
    #[must_use]
    pub fn init() -> Self {
        // SAFETY: enables `ADC1EN` before configuring `ADC1`.
        unsafe { modify(RCC_BASE + rcc::APB2ENR, 0, rcc::APB2ENR_ADC1) };
        Self::init_clocked()
    }

    pub(crate) fn init_clocked() -> Self {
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
    #[allow(clippy::unused_self)] // typestate token proves ADC1 init
    pub fn read_raw(&self, channel: AdcChannel) -> Option<u16> {
        // SAFETY: `ADC1` is clocked, calibrated, and enabled by `Adc1::init`.
        unsafe {
            write(ADC1_BASE + adc1::CHSELR, channel.chselr_bit());
            write(ADC1_BASE + adc1::ISR, adc1::ISR_EOC);
            write(ADC1_BASE + adc1::CR, adc1::CR_ADSTART);
            if !poll_until(ADC1_BASE + adc1::ISR, adc1::ISR_EOC, adc1::ISR_EOC) {
                return None;
            }
            let [b0, b1, ..] = (read(ADC1_BASE + adc1::DR) & 0x0fff).to_le_bytes();
            Some(u16::from_le_bytes([b0, b1]))
        }
    }
}

/// Convert raw 12-bit ADC counts to millivolts assuming a 3300 mV reference:
/// `(counts * 3300) >> 12` (integer-only, zero division).
#[inline]
#[must_use]
pub const fn counts_to_mv(counts: u16) -> u16 {
    let [lo, hi] = counts.to_le_bytes();
    let mv = (u32::from_le_bytes([lo, hi, 0, 0]) * 3_300) >> 12;
    let [b0, b1, ..] = mv.to_le_bytes();
    u16::from_le_bytes([b0, b1])
}

/// Convert a millivolt threshold (`0..=3300 mV`) into 12-bit ADC counts
/// at compile time (`ceil(mv * 4096 / 3300)`, clamped to `4095`).
#[inline]
#[must_use]
pub const fn mv_to_counts(mv: u16) -> u16 {
    let [lo, hi] = mv.to_le_bytes();
    let num = u32::from_le_bytes([lo, hi, 0, 0]) << 12;
    let counts = num.div_ceil(3_300);
    if counts >= 4_095 {
        4_095
    } else {
        let [b0, b1, ..] = counts.to_le_bytes();
        u16::from_le_bytes([b0, b1])
    }
}

const _: () = {
    assert!(mv_to_counts(0) == 0);
    assert!(mv_to_counts(2_500) == 3_104);
    assert!(counts_to_mv(3_103) < 2_500);
    assert!(counts_to_mv(3_104) >= 2_500);
    assert!(mv_to_counts(3_000) == 3_724);
    assert!(counts_to_mv(3_723) < 3_000);
    assert!(counts_to_mv(3_724) >= 3_000);
    assert!(mv_to_counts(3_300) == 4_095);
};
