//! Cortex-M0 core control helpers built on `cortex-m`.

use super::mmio::write;

/// Cortex-M0 `SCB->AIRCR` address (ARMv6-M ARM §B3.2.6).
const SCB_AIRCR: u32 = 0xe000_ed0c;
/// `VECTKEY` (`0x05FA << 16`) | `SYSRESETREQ` (`1 << 2`); Cortex-M0 has no `PRIGROUP` field.
const SCB_AIRCR_SYSRESETREQ: u32 = 0x05fa_0004;

/// Mask all configurable interrupts (`cpsid i`).
#[inline]
pub fn disable_interrupts() {
    cortex_m::interrupt::disable();
}

/// Request a Cortex-M0 system reset via `SCB->AIRCR` (`SYSRESETREQ`).
#[inline(never)]
pub fn sys_reset() -> ! {
    cortex_m::asm::dsb();
    // SAFETY: writing `VECTKEY | SYSRESETREQ` to `SCB->AIRCR` triggers a clean ARMv6-M reset.
    unsafe { write(SCB_AIRCR, SCB_AIRCR_SYSRESETREQ) };
    cortex_m::asm::dsb();
    halt()
}

/// Halt the core in an infinite loop without emitting `yield` (Unicorn-safe).
#[allow(clippy::inline_always)]
#[inline(always)]
pub fn halt() -> ! {
    loop {
        cortex_m::asm::nop();
    }
}

/// Set `MSP` to `INITIAL_MSP` and branch directly to a Thumb `entry_pc`.
///
/// Only call from privileged Thread mode using `MSP` (`CONTROL.SPSEL == 0`),
/// which holds from hardware reset throughout `lcm-shim` and `lcm-bootloader`.
///
/// # Safety
///
/// - `entry_pc` must be a valid odd Thumb address inside main flash.
/// - Interrupts must be masked and `CONTROL.SPSEL` must be `0`.
#[allow(clippy::inline_always)]
#[inline(always)]
pub unsafe fn jump_with_msp(msp: u32, entry_pc: u32) -> ! {
    // SAFETY: caller guarantees `CONTROL.SPSEL == 0`, interrupts masked, and a
    // valid odd Thumb `entry_pc`. Skips `cortex_m::asm::bootstrap`'s redundant
    // `mrs/bics/msr CONTROL` sequence (saves 14 bytes in both shim and bootloader).
    unsafe {
        core::arch::asm!(
            "msr MSP, {msp}",
            "isb",
            "bx {pc}",
            msp = in(reg) msp,
            pc = in(reg) entry_pc,
            options(noreturn),
        )
    }
}
