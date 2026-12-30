//! Bootloader-inherited peripheral handles for HK32F030M applications.

use super::adc::Adc1;
use super::mmio::{read, write};
use super::tim1::Pwm977Hz;
use super::time::MillisecondTick;
use super::usart::Uart1Ready;
pub use crate::regs::{AhbClocks, Apb2Clocks, ResetCause};
use crate::regs::{RCC_BASE, rcc};

/// Peripherals the app inherits from the bootloader.
///
/// This minimal contract covers only the millisecond tick and `USART1`; it does
/// not assume that `TIM1` or `ADC1` clocks or registers were initialized.
#[derive(Debug)]
pub struct BootPeripherals {
    /// Free-running 1 ms `SysTick` timer configured by the bootloader.
    pub tick: MillisecondTick,
    /// `USART1` configured for 8N1 polling by the bootloader.
    pub uart1: Uart1Ready,
}

const _: () = {
    assert!(core::mem::size_of::<BootPeripherals>() == 0);
};

impl BootPeripherals {
    /// Claim handles to the minimal peripherals initialized by the bootloader.
    ///
    /// # Safety
    ///
    /// Call only after the bootloader initialized 32 MHz HSI, 1 ms `SysTick`, and
    /// `USART1` for 8N1 polling. Callers must not alias these peripherals.
    #[must_use]
    pub const unsafe fn from_bootloader() -> Self {
        // SAFETY: caller upholds the bootloader peripheral-init contract.
        unsafe {
            Self {
                tick: MillisecondTick::inherited(),
                uart1: Uart1Ready::inherited(),
            }
        }
    }

    /// Enable both `TIM1` and `ADC1` in one `RCC_APB2ENR` write and initialize
    /// 976.6 Hz inverted PWM and synchronous `PCLK / 4` `ADC1`.
    #[must_use]
    pub fn start_pwm_977hz_and_adc1(&self) -> (Pwm977Hz, Adc1) {
        let apb2enr = RCC_BASE + rcc::APB2ENR;
        // SAFETY: enables `TIM1EN | ADC1EN` before initializing `TIM1` and `ADC1`.
        unsafe {
            write(
                apb2enr,
                read(apb2enr) | Apb2Clocks::TIM1.union(Apb2Clocks::ADC1).bits(),
            );
        }
        (Pwm977Hz::init_977hz(), Adc1::init_clocked())
    }
}
