//! `TIM1_CH2` 100 Hz PWM driver implementing `embedded-hal::pwm::SetDutyCycle`.

use super::mmio::write;
use crate::regs::{TIM1_BASE, tim1};
use core::convert::Infallible;
use embedded_hal::pwm::{ErrorType, SetDutyCycle};

/// Auto-reload value (`9999`) for a 100 Hz PWM period at a 1 MHz timer tick.
pub const TIM1_PERIOD: u32 = 9999;

/// `TIM1` channel 2 PWM output (`PB4` `AF3`) with Floatwheel inverted polarity:
/// `CCR2 = 9999` is off (`0%`), `CCR2 = 99` is `100%` (matching
/// `Set_Headlights_Brightness`).
#[derive(Clone, Copy, Debug, Default)]
pub struct Tim1Ch2Pwm;

impl Tim1Ch2Pwm {
    /// Initialize `TIM1_CH2` for 100 Hz PWM at 32 MHz `PCLK` with output off.
    pub fn init_100hz() {
        // SAFETY: loader-only `TIM1` initialization after `TIM1EN` clock gate.
        unsafe {
            write(TIM1_BASE + tim1::PSC, 31); // 32 MHz / 32 = 1 MHz
            write(TIM1_BASE + tim1::ARR, TIM1_PERIOD); // 100 Hz period
            write(TIM1_BASE + tim1::CCR2, TIM1_PERIOD); // lights off at boot
            write(TIM1_BASE + tim1::CCMR1, 0x7000); // OC2M = PWM2
            write(TIM1_BASE + tim1::CR2, 0x0400); // OIS2 = Set, OIS2N = Reset
            write(TIM1_BASE + tim1::CCER, 0x00f0); // CC2E | CC2P(Low) | CC2NE | CC2NP(Low)
            write(TIM1_BASE + tim1::BDTR, 0x8000); // MOE
            write(TIM1_BASE + tim1::EGR, 1); // UG
            write(TIM1_BASE + tim1::CR1, 1); // CEN
        }
    }

    /// Write raw `TIM1_CCR2` compare register.
    #[inline]
    pub fn set_compare(ccr2: u32) {
        // SAFETY: `TIM1_CCR2` is a valid compare register permitted in apps.
        unsafe {
            write(TIM1_BASE + tim1::CCR2, ccr2);
        }
    }
}

impl ErrorType for Tim1Ch2Pwm {
    type Error = Infallible;
}

impl SetDutyCycle for Tim1Ch2Pwm {
    #[inline]
    fn max_duty_cycle(&self) -> u16 {
        100
    }

    #[inline]
    fn set_duty_cycle(&mut self, duty: u16) -> Result<(), Self::Error> {
        let pct = u32::from(duty.min(100));
        let ccr2 = if pct == 0 {
            TIM1_PERIOD
        } else {
            TIM1_PERIOD - pct * 99
        };
        Self::set_compare(ccr2);
        Ok(())
    }
}
