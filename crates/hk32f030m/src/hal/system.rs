//! Cortex-M0 core control helpers built on `cortex-m`.

use super::gpio::LockedGpio;
use super::mmio::write;
use crate::MainFlashPage;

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

/// Reset MSP to `INITIAL_MSP` and branch directly to a verified Thumb `entry_pc`.
///
/// Consumes [`LockedGpio`] to prove `GPIOA` and `GPIOB` have been frozen before
/// transferring control to a vector-less application slot.
///
/// # Safety
///
/// - `entry_pc` must be a valid odd Thumb address inside main flash.
/// - Interrupts must be masked before jumping.
#[inline]
pub unsafe fn bootload_entry(_locked: LockedGpio, entry_pc: u32) -> ! {
    // SAFETY: caller verified `entry_pc` is a valid Thumb entry inside main flash,
    // masked interrupts, locked GPIO ports, and runs on MSP from reset.
    unsafe { jump_with_msp(crate::INITIAL_MSP, entry_pc) }
}

/// Reset MSP from `vector_table[0]` and branch to `vector_table[1]`.
///
/// Consumes [`LockedGpio`] to prove `GPIOA` and `GPIOB` have been frozen and
/// confirmed on the second `GPIOx_LCKR` confirmation read before handing
/// control to an application slot. Because the HK32F030M vendor driver
/// restricts `GPIO_PinLockConfig` to ports A and B, callers must either inspect
/// [`LockedGpio::gpioc_locked`] / [`LockedGpio::gpiod_locked`] or enforce
/// unconditional static audit rules for `GPIOC` and `GPIOD` (including `PD5` SWDIO).
///
/// [`MainFlashPage`] statically guarantees that the vector table address is
/// 128-byte-aligned and inside main flash, never in Option Bytes, peripherals,
/// or at a misaligned address.
///
/// # Safety
///
/// - The vector table must contain a valid initial stack pointer and Thumb
///   reset vector.
/// - Interrupts must be masked (e.g. via [`disable_interrupts`]) before
///   switching `MSP` and jumping to the target image.
#[inline]
pub unsafe fn bootload(_locked: LockedGpio, vector_table: MainFlashPage) -> ! {
    // SAFETY: caller verified the target slot's MSP and Thumb reset vector,
    // masked interrupts, and proved via `LockedGpio` that `GPIOA` and `GPIOB`
    // are locked until reset. Reading `base` and `base + 4` with independent
    // `without_provenance` pointers avoids `cortex_m::asm::bootload`'s
    // `pointer::offset(1)` provenance requirement before `bootstrap` sets MSP
    // and branches to the reset handler.
    unsafe {
        let base = super::mmio::addr_to_usize(vector_table.address());
        let msp = core::ptr::without_provenance::<u32>(base).read_volatile();
        let reset = core::ptr::without_provenance::<u32>(base.wrapping_add(4)).read_volatile();
        cortex_m::asm::bootstrap(
            core::ptr::without_provenance::<u32>(super::mmio::addr_to_usize(msp)),
            core::ptr::without_provenance::<u32>(super::mmio::addr_to_usize(reset)),
        )
    }
}
