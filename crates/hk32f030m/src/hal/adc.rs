//! Polled single-channel ADC1 support for HK32F030MF4P6.

use super::mmio::{modify, read, write};
use crate::regs::{ADC1_BASE, RCC_BASE, adc1, rcc};

const ADC_TIMEOUT: u32 = 100_000;

/// Zero-sized proof that ADC1 is calibrated, enabled, and ready for conversions.
#[derive(Debug)]
pub struct Adc1Ready {
    _private: (),
}

/// A supported single-ended ADC1 input channel.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AdcChannel {
    /// ADC channel 2, mapped to `PD2` by the board.
    Pd2,
    /// ADC channel 3, mapped to `PD3` by the board.
    Pd3,
    /// ADC channel 4, mapped to `PC4` by the board.
    Pc4,
}

impl AdcChannel {
    const fn selection(self) -> u32 {
        match self {
            Self::Pd2 => adc1::CHSEL_2,
            Self::Pd3 => adc1::CHSEL_3,
            Self::Pc4 => adc1::CHSEL_4,
        }
    }
}

impl Adc1Ready {
    /// Calibrate and enable ADC1, returning `None` if bounded readiness waits expire.
    #[must_use]
    pub fn start_adc1() -> Option<Self> {
        // SAFETY: enable ADC1's APB2 clock before accessing its register block.
        unsafe { modify(RCC_BASE + rcc::APB2ENR, 0, rcc::APB2ENR_ADC1) };
        let cr = ADC1_BASE + adc1::CR;
        // Clear any stale enable state and calibrate while disabled.
        // SAFETY: ADC1_CR belongs to this initialization path.
        unsafe {
            modify(cr, adc1::CR_ADEN, 0);
            modify(cr, 0, adc1::CR_ADCAL);
        }
        let mut remaining = ADC_TIMEOUT;
        // SAFETY: ADC1_CR is readable and ADCAL clears when calibration ends.
        while unsafe { read(cr) } & adc1::CR_ADCAL != 0 {
            if remaining == 0 {
                return None;
            }
            remaining -= 1;
            cortex_m::asm::nop();
        }
        // Longest sample window is used for the board's external analog sources.
        // SAFETY: ADC1 sampling-time register is valid while converter is disabled.
        unsafe {
            write(ADC1_BASE + adc1::SMPR, adc1::SMPR_239_5_CYCLES);
            modify(ADC1_BASE + adc1::CFGR1, adc1::CFGR1_CONT, 0);
            write(ADC1_BASE + adc1::ISR, adc1::ISR_ADRDY | adc1::ISR_EOC);
            modify(cr, 0, adc1::CR_ADEN);
        }
        remaining = ADC_TIMEOUT;
        // SAFETY: ADC1_ISR is readable and ADRDY is set once enabled.
        while unsafe { read(ADC1_BASE + adc1::ISR) } & adc1::ISR_ADRDY == 0 {
            if remaining == 0 {
                return None;
            }
            remaining -= 1;
            cortex_m::asm::nop();
        }
        Some(Self { _private: () })
    }

    /// Select and sample one channel, returning `None` if conversion times out.
    #[must_use]
    pub fn read_raw(&self, ch: AdcChannel) -> Option<u16> {
        // SAFETY: this token uniquely owns the initialized ADC1 conversion path.
        unsafe {
            write(ADC1_BASE + adc1::CHSELR, ch.selection());
            write(ADC1_BASE + adc1::ISR, adc1::ISR_EOC);
            modify(ADC1_BASE + adc1::CR, 0, adc1::CR_ADSTART);
        }
        let mut remaining = ADC_TIMEOUT;
        // SAFETY: ADC1_ISR reports EOC and ADC1_DR holds a 12-bit conversion.
        while unsafe { read(ADC1_BASE + adc1::ISR) } & adc1::ISR_EOC == 0 {
            if remaining == 0 {
                return None;
            }
            remaining -= 1;
            cortex_m::asm::nop();
        }
        // SAFETY: reading DR consumes the completed conversion result.
        let [low, high, _, _] = unsafe { read(ADC1_BASE + adc1::DR) }.to_le_bytes();
        Some(u16::from_le_bytes([low, high]))
    }
}
