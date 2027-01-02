//! Bootloader-inherited peripheral handles for HK32F030M applications.

use super::adc::Adc1;
use super::mmio::{read, write};
use super::system;
use super::tim1::Pwm977Hz;
use super::time::MillisecondTick;
use super::usart::Uart1Ready;
use crate::memory::HSI_TRIM_ADDR;
pub use crate::regs::{AhbClocks, Apb2Clocks};
use crate::regs::{
    FLASH_CTRL_BASE, HSI_HZ, RCC_BASE, SYST_CSR, SYST_CSR_ENABLE_CLKSOURCE, SYST_CVR, SYST_RVR,
    UART_BAUD_RATE, flash as flash_regs, rcc,
};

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

/// Reset causes captured and cleared once at reset entry.
#[derive(Clone, Copy)]
pub struct ResetFlags(u32);

impl ResetFlags {
    /// Read and clear the reset flags.
    ///
    /// # Safety
    ///
    /// Call once at reset entry with exclusive access to RCC.
    #[inline]
    #[must_use]
    pub unsafe fn take() -> Self {
        #[expect(
            clippy::multiple_unsafe_ops_per_block,
            reason = "read and clear the reset flags as one sequence"
        )]
        // SAFETY: the caller owns RCC and its reset flags.
        unsafe {
            let csr = read(RCC_BASE + rcc::CSR);
            write(RCC_BASE + rcc::CSR, csr | rcc::CSR_RMVF);
            Self(csr)
        }
    }

    /// Read the reset flags without clearing `RCC_CSR`.
    ///
    /// Preserves all reset flags for later boot stages (such as Stage-1 `lcm-bootloader`).
    #[expect(
        clippy::inline_always,
        reason = "keeps Stage-0 reset inspection inline and stackless"
    )]
    #[inline(always)]
    #[must_use]
    pub fn peek() -> Self {
        // SAFETY: `RCC_CSR` is a valid, side-effect-free readable status register.
        Self(unsafe { read(RCC_BASE + rcc::CSR) })
    }

    /// Whether any warm-reset flag in the high nibble (`RCC_CSR` bits `28..=31`,
    /// including `SFTRSTF` and `IWDGRSTF`) is set.
    #[expect(
        clippy::inline_always,
        reason = "keeps Stage-0 warm-reset check to a single Thumb-1 shift"
    )]
    #[inline(always)]
    #[must_use]
    pub const fn is_warm_reset(self) -> bool {
        (self.0 >> const { rcc::CSR_SFTRSTF.trailing_zeros() }) != 0
    }

    /// Whether neither a watchdog nor a software reset caused this boot.
    #[inline]
    #[must_use]
    pub const fn is_cold_boot(self) -> bool {
        self.0 & (rcc::CSR_IWDGRSTF | rcc::CSR_SFTRSTF) == 0
    }
}

/// Wait for HSI to become the system clock, resetting on timeout.
///
/// # Safety
///
/// RCC must be exclusively owned and HSI must have been enabled.
#[inline]
pub unsafe fn wait_for_hsi_clock(wait_limit: u32) {
    let mut wait = wait_limit;
    // SAFETY: caller owns RCC and has enabled HSI.
    while unsafe { read(RCC_BASE + rcc::CFGR) } & rcc::CFGR_SWS_MASK != rcc::CFGR_SWS_HSI {
        if wait == 0 {
            system::sys_reset();
        }
        wait -= 1;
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
    /// Initialize the 1 ms polling tick and USART1 at [`UART_BAUD_RATE`], 8N1.
    ///
    /// # Safety
    ///
    /// Call once with exclusive ownership of `SysTick` and `USART1` after enabling
    /// their clocks at 32 MHz, with interrupts disabled.
    #[inline]
    #[must_use]
    pub unsafe fn initialize_32mhz() -> Self {
        const RELOAD: u32 =
            crate::regs::SysTickReload::from_hz(HSI_HZ, core::num::NonZeroU32::new(1_000).unwrap())
                .raw();
        const BAUD: u32 = crate::regs::BaudDivider::from_pclk(
            HSI_HZ,
            core::num::NonZeroU32::new(UART_BAUD_RATE).unwrap(),
        )
        .raw();
        #[expect(
            clippy::multiple_unsafe_ops_per_block,
            reason = "initialize the timer and UART before claiming their handles"
        )]
        // SAFETY: caller owns both clocked peripherals and guarantees their frequency.
        unsafe {
            write(SYST_RVR, RELOAD);
            write(SYST_CVR, 0);
            write(SYST_CSR, SYST_CSR_ENABLE_CLKSOURCE);
            write(crate::regs::USART1_BASE + crate::regs::usart1::BRR, BAUD);
            write(
                crate::regs::USART1_BASE + crate::regs::usart1::CR1,
                crate::regs::usart1::CR1_ENABLE_TX_RX,
            );
            Self::from_bootloader()
        }
    }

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
        (Pwm977Hz::init(), Adc1::init_clocked())
    }
}
