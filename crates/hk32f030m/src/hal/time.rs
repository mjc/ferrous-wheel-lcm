//! Cortex-M0 `SysTick` 1 ms timer implementing `embedded-hal::delay::DelayNs`.

use super::clock::Hsi32Clocks;
pub use crate::regs::SysTickReload;
use cortex_m::peripheral::SYST;
use embedded_hal::delay::DelayNs;

const SYST_CSR_COUNTFLAG: u32 = 1 << 16;
const SYST_CSR_ENABLE_PROCESSOR_CLK: u32 = (1 << 2) | (1 << 0);

/// Configure the Cortex-M0 `SysTick` timer with a validated 24-bit [`SysTickReload`]
/// using the processor clock and no `SysTick` interrupt.
///
/// Requires `&Hsi32Clocks` so the reload divider matches the active 32 MHz `HCLK`.
pub fn init_systick(_clocks: &Hsi32Clocks, reload: SysTickReload) {
    // SAFETY: single-owner bare-metal initialization of the Cortex-M0 SysTick block.
    unsafe {
        let syst = &*SYST::PTR;
        syst.rvr.write(reload.raw());
        syst.cvr.write(0);
        syst.csr.write(SYST_CSR_ENABLE_PROCESSOR_CLK);
    }
}

/// Return `true` if `SysTick` wrapped since the previous poll (clearing `COUNTFLAG`).
#[inline]
#[must_use]
pub fn tick() -> bool {
    // SAFETY: reading `SYST->CSR` is side-effect safe (clears COUNTFLAG).
    unsafe { (*SYST::PTR).csr.read() & SYST_CSR_COUNTFLAG != 0 }
}

/// Blocking millisecond delay backed by the 1 ms Cortex-M0 `SysTick` counter.
#[derive(Clone, Copy, Debug, Default)]
pub struct SysTickDelay;

impl SysTickDelay {
    /// Wait `ms` 1 ms `SysTick` intervals.
    #[inline(never)]
    pub fn wait_ms(mut ms: u32) {
        while ms != 0 {
            if tick() {
                ms -= 1;
            }
        }
    }
}

impl DelayNs for SysTickDelay {
    #[inline]
    fn delay_ns(&mut self, ns: u32) {
        Self::wait_ms(ns.div_ceil(1_000_000));
    }

    #[inline]
    fn delay_us(&mut self, us: u32) {
        Self::wait_ms(us.div_ceil(1_000));
    }

    #[inline]
    fn delay_ms(&mut self, ms: u32) {
        Self::wait_ms(ms);
    }
}
