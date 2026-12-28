//! HK32F030M RCC reset-cause inspection and HSI 32 MHz clock initialization.

use super::mmio::{modify, read, write};
use crate::memory::HSI_TRIM_ADDR;
pub use crate::regs::{AhbClocks, Apb2Clocks, ResetCause};
use crate::regs::{BaudDivider, FLASH_CTRL_BASE, RCC_BASE, SysTickReload, flash, rcc};

/// Zero-sized proof that the HK32F030M system clock (`HCLK = PCLK`) is running
/// on trimmed 32 MHz HSI with 2 flash wait states.
///
/// Required by [`crate::hal::tim1::Tim1Ch2Pwm::init_100hz`],
/// [`crate::hal::usart::Usart1::init`], and [`crate::hal::time::init_systick`]
/// so baud rates and timer periods cannot be initialized before 32 MHz clock setup.
#[derive(Debug)]
pub struct Hsi32Clocks {
    _private: (),
}

const _: () = {
    assert!(core::mem::size_of::<Hsi32Clocks>() == 0);
};

impl Hsi32Clocks {
    /// Configured `SYSCLK`, `HCLK`, and `PCLK` frequency (32 MHz).
    pub const SYSCLK_HZ: u32 = 32_000_000;

    /// Compute the compile-time validated `USART1_BRR` divider for `BAUD` at 32 MHz `PCLK`.
    #[inline]
    #[must_use]
    #[allow(clippy::unused_self)] // typestate token proves 32 MHz PCLK
    pub const fn baud_divider<const BAUD: u32>(&self) -> BaudDivider {
        const { BaudDivider::from_pclk(Self::SYSCLK_HZ, BAUD) }
    }

    /// Compute the compile-time validated 24-bit `SysTick` reload for `HZ` at 32 MHz `HCLK`.
    #[inline]
    #[must_use]
    #[allow(clippy::unused_self)] // typestate token proves 32 MHz HCLK
    pub const fn systick_reload_hz<const HZ: u32>(&self) -> SysTickReload {
        const { SysTickReload::from_hz(Self::SYSCLK_HZ, HZ) }
    }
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
    ResetCause::from_csr(csr)
}

/// Enable typed AHB and APB2 peripheral clock gates.
pub fn enable_clocks(ahb: AhbClocks, apb2: Apb2Clocks) {
    // SAFETY: enabling clock gates in `RCC_AHBENR` and `RCC_APB2ENR`.
    unsafe {
        modify(RCC_BASE + rcc::AHBENR, 0, ahb.bits());
        modify(RCC_BASE + rcc::APB2ENR, 0, apb2.bits());
    }
}

/// Configure HK32F030M for 32 MHz HSI, `HCLK = PCLK = 32 MHz`, 2 flash wait
/// states, factory HSI trim (`0x1FFF_F820`), and flash interface clock `/8`
/// (matching vendor `SystemInit`), returning [`Hsi32Clocks`].
#[must_use]
pub fn init_hsi32() -> Hsi32Clocks {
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
    Hsi32Clocks { _private: () }
}
