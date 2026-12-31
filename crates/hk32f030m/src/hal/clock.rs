//! Bootloader-inherited peripheral handles for HK32F030M applications.

use super::adc::Adc1;
use super::mmio::{read, write};
use super::system;
use super::tim1::Pwm977Hz;
use super::time::MillisecondTick;
use super::usart::Uart1Ready;
use crate::memory::HSI_TRIM_ADDR;
pub use crate::regs::{AhbClocks, Apb2Clocks, ResetCause};
use crate::regs::{FLASH_CTRL_BASE, RCC_BASE, flash as flash_regs, rcc};

/// Configure `FLASH_ACR` to 2 wait states, apply factory `HSI_TRIM` when valid,
/// enable the 32 MHz HSI oscillator, and poll `HSIRDY` (resetting on timeout).
///
/// # Safety
///
/// Must be called once at loader entry with interrupts disabled before flash
/// or peripheral clock dividers depend on 32 MHz HSI.
#[expect(
    clippy::inline_always,
    reason = "single-use loader init avoids call overhead and keeps flash within budget"
)]
#[inline(always)]
pub unsafe fn init_hsi_32mhz(wait_limit: u32) {
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "atomic FLASH_ACR 2WS, HSI trim, and HSIRDY poll sequence"
    )]
    // SAFETY: caller guarantees reset entry with interrupts disabled.
    unsafe {
        let flash_acr = FLASH_CTRL_BASE + flash_regs::ACR;
        write(
            flash_acr,
            (read(flash_acr) & !flash_regs::FLASH_ACR_LATENCY_MASK)
                | flash_regs::FLASH_ACR_LATENCY_2WS,
        );
        let trim = read(HSI_TRIM_ADDR);
        let mut cr = read(RCC_BASE + rcc::CR) | rcc::CR_HSION;
        let trimmed = (trim << rcc::CR_HSITRIM_SHIFT) & rcc::CR_HSITRIM_MASK;
        if trimmed != 0 && (trim & (trim >> 16)) == 0 {
            cr = (cr & !rcc::CR_HSITRIM_MASK) | trimmed;
        }
        write(RCC_BASE + rcc::CR, cr);
        let mut wait = wait_limit;
        while read(RCC_BASE + rcc::CR) & rcc::CR_HSIRDY == 0 {
            if wait == 0 {
                system::sys_reset();
            }
            wait -= 1;
        }
    }
}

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
        #[expect(
            clippy::multiple_unsafe_ops_per_block,
            reason = "claims both bootloader-initialized peripheral ZST tokens together"
        )]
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
        #[expect(
            clippy::multiple_unsafe_ops_per_block,
            reason = "read-modify-write RCC_APB2ENR to enable TIM1EN and ADC1EN"
        )]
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
