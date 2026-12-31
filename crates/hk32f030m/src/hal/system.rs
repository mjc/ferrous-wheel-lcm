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
#[expect(
    clippy::inline_always,
    reason = "keeps shim and loader halt paths free of call overhead"
)]
#[inline(always)]
pub fn halt() -> ! {
    loop {
        cortex_m::asm::nop();
    }
}

/// Pass a 2-argument `extern "C"` function pointer through a no-op register
/// barrier so LLVM keeps an indirect `blx` call instead of folding a
/// flash-to-SRAM call into a Thumb-1 long-call veneer.
#[cfg(target_arch = "arm")]
#[expect(
    clippy::inline_always,
    reason = "inline no-op barrier avoids spilling callee-saved registers in flash_ramcode"
)]
#[inline(always)]
#[expect(
    clippy::pointers_in_nomem_asm_block,
    reason = "empty barrier does not dereference the function pointer"
)]
#[must_use]
pub fn opaque_fn2<A, B, R>(
    mut f: unsafe extern "C" fn(A, B) -> R,
) -> unsafe extern "C" fn(A, B) -> R {
    // SAFETY: empty barrier leaves `f` unchanged and touches no memory or stack.
    unsafe {
        core::arch::asm!(
            "/* {0} */",
            inout(reg) f,
            options(nomem, nostack, preserves_flags),
        );
    }
    f
}

/// Host fallback for [`opaque_fn2`].
#[cfg(not(target_arch = "arm"))]
#[inline]
#[must_use]
pub fn opaque_fn2<A, B, R>(f: unsafe extern "C" fn(A, B) -> R) -> unsafe extern "C" fn(A, B) -> R {
    f
}

/// Branch directly to a validated Thumb `entry_pc` without modifying `MSP`.
///
/// Intended for stackless reset shims (such as `lcm-shim`) whose `SP` is
/// already at `INITIAL_MSP` and `CONTROL.SPSEL == 0`.
///
/// # Safety
///
/// - `entry_pc` must be a valid odd Thumb address inside main flash.
/// - No interrupts may be enabled and `SP` must already point to a valid stack.
#[expect(
    clippy::inline_always,
    reason = "stackless shim must branch directly without pushing a frame"
)]
#[inline(always)]
pub unsafe fn branch_entry(entry_pc: u32) -> ! {
    // SAFETY: caller validated `entry_pc` as an odd Thumb address inside main
    // flash with interrupts masked and a valid `MSP`.
    unsafe {
        core::arch::asm!(
            "bx {pc}",
            pc = in(reg) entry_pc,
            options(noreturn),
        )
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
#[expect(
    clippy::inline_always,
    reason = "saves 14 B in shim and bootloader by skipping CONTROL setup"
)]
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
