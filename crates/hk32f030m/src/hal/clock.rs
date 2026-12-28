//! HK32F030M RCC reset-cause inspection and HSI 32 MHz clock initialization.

use super::mmio::{modify, read, write};
use crate::memory::HSI_TRIM_ADDR;
use crate::regs::{FLASH_CTRL_BASE, RCC_BASE, flash, rcc};

/// Reset flags captured from `RCC_CSR` before clearing them at startup.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ResetCause {
    /// True if the previous reset was triggered by the independent watchdog.
    pub iwdg: bool,
    /// True if the previous reset was either a software reset or watchdog reset.
    pub warm: bool,
}

/// Read `RCC_CSR` reset flags and immediately clear them (`RMVF`).
#[must_use]
pub fn read_and_clear_reset_cause() -> ResetCause {
    let csr_addr = RCC_BASE + rcc::CSR;
    // SAFETY: `RCC_CSR` is a valid reset-control register; setting `RMVF` clears flags.
    let csr = unsafe {
        let csr = read(csr_addr);
        write(csr_addr, csr | rcc::CSR_RMVF);
        csr
    };
    ResetCause {
        iwdg: csr & rcc::CSR_IWDGRSTF != 0,
        warm: csr & (rcc::CSR_SFTRSTF | rcc::CSR_IWDGRSTF) != 0,
    }
}

/// Enable AHB and APB2 peripheral clocks.
pub fn enable_clocks(ahb_mask: u32, apb2_mask: u32) {
    // SAFETY: enabling clock gates in `RCC_AHBENR` and `RCC_APB2ENR`.
    unsafe {
        modify(RCC_BASE + rcc::AHBENR, 0, ahb_mask);
        modify(RCC_BASE + rcc::APB2ENR, 0, apb2_mask);
    }
}

/// Configure HK32F030M for 32 MHz HSI, `HCLK = PCLK = 32 MHz`, 2 flash wait
/// states, factory HSI trim (`0x1FFF_F820`), and flash interface clock `/8`
/// (matching vendor `SystemInit`).
pub fn init_hsi32() {
    // SAFETY: loader-only clock initialization before flash or UART use.
    unsafe {
        modify(
            FLASH_CTRL_BASE + flash::ACR,
            flash::FLASH_ACR_LATENCY_MASK,
            flash::FLASH_ACR_LATENCY_2WS,
        );
        let trim = read(HSI_TRIM_ADDR);
        if trim & (trim >> 16) == 0 {
            modify(
                RCC_BASE + rcc::CR,
                rcc::CR_HSITRIM_MASK,
                (trim & rcc::CR_HSITRIM_VALUE_MASK) << rcc::CR_HSITRIM_SHIFT,
            );
        }
        while read(RCC_BASE + rcc::CR) & rcc::CR_HSIRDY == 0 {
            cortex_m::asm::nop();
        }
        modify(
            RCC_BASE + rcc::FLASH_CLK_DIV,
            rcc::FLASH_CLK_DIV_MASK,
            rcc::FLASH_CLK_DIV_8,
        );
        modify(RCC_BASE + rcc::CFGR, rcc::CFGR_HSI_PRESCALER_MASK, 0);
        modify(RCC_BASE + rcc::CFGR3, rcc::CFGR3_USART1SW_MASK, 0);
    }
}
