//! Polled single-channel ADC1 support for HK32F030MF4P6.

use super::mmio::{modify, read, write};
use crate::regs::{ADC1_BASE, RCC_BASE, adc1, rcc};

const ADC_TIMEOUT: u32 = 100_000;

/// Zero-sized proof that ADC1 is calibrated, enabled, and ready for conversions.
#[derive(Debug)]
pub struct Adc1Ready {
    _private: (),
}

/// A supported single-ended ADC1 input channel on HK32F030MF4P6 TSSOP-20.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AdcChannel {
    /// ADC channel 2 (`AIN2`), mapped to `PC4` (TSSOP-20 pin 14).
    Pc4,
    /// ADC channel 3 (`AIN3`), mapped to `PD3` (TSSOP-20 pin 20).
    Pd3,
    /// ADC channel 4 (`AIN4`), mapped to `PD2` (TSSOP-20 pin 19).
    Pd2,
}

impl AdcChannel {
    const fn selection(self) -> u32 {
        match self {
            Self::Pc4 => adc1::CHSEL_2,
            Self::Pd3 => adc1::CHSEL_3,
            Self::Pd2 => adc1::CHSEL_4,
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
        // Disable an already-enabled converter via `ADDIS` (clearing `ADEN` directly is a no-op).
        // SAFETY: ADC1_CR belongs to this initialization path.
        if unsafe { read(cr) } & adc1::CR_ADEN != 0 {
            // SAFETY: writing ADDIS requests a hardware disable when ADEN == 1.
            unsafe { modify(cr, 0, adc1::CR_ADDIS) };
            let mut remaining = ADC_TIMEOUT;
            // SAFETY: ADC1_CR.ADEN clears in hardware once the disable finishes.
            while unsafe { read(cr) } & adc1::CR_ADEN != 0 {
                if remaining == 0 {
                    return None;
                }
                remaining -= 1;
                cortex_m::asm::nop();
            }
        }
        // Select synchronous `PCLK / 4` (8 MHz at 32 MHz PCLK) while disabled, then calibrate.
        // SAFETY: ADC1 is disabled (`ADEN == 0`), so `CFGR2.CKMODE` and `CR.ADCAL` are writable.
        unsafe {
            modify(
                ADC1_BASE + adc1::CFGR2,
                adc1::CFGR2_CKMODE_MASK,
                adc1::CFGR2_CKMODE_PCLK_DIV4,
            );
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
        // Wait >= 4 ADC clock cycles (>= 16 HCLK cycles at PCLK/4) after ADCAL clears before ADEN.
        // SAFETY: ADC1 sampling-time and config registers are valid while converter is disabled.
        unsafe {
            write(ADC1_BASE + adc1::SMPR, adc1::SMPR_239_5_CYCLES);
            modify(ADC1_BASE + adc1::CFGR1, adc1::CFGR1_CONT, 0);
            write(ADC1_BASE + adc1::ISR, adc1::ISR_ADRDY | adc1::ISR_EOC);
        }
        for _ in 0..16 {
            cortex_m::asm::nop();
        }
        // SAFETY: calibration finished and >= 4 ADC cycles have elapsed.
        unsafe { modify(cr, 0, adc1::CR_ADEN) };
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
