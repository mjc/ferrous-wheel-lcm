//! Cortex-M0 core control helpers built on `cortex-m`.

use cortex_m::peripheral::SCB;

/// Mask all configurable interrupts (`cpsid i`).
#[inline]
pub fn disable_interrupts() {
    cortex_m::interrupt::disable();
}

/// Request a Cortex-M0 system reset via `SCB->AIRCR` (`SYSRESETREQ`).
#[inline(never)]
pub fn sys_reset() -> ! {
    SCB::sys_reset()
}

/// Halt the core in an infinite loop without emitting `yield` (Unicorn-safe).
#[inline(never)]
pub fn halt() -> ! {
    loop {
        cortex_m::asm::nop();
    }
}

/// Reset MSP from `vector_table_addr[0]` and branch to `vector_table_addr[1]`.
///
/// # Safety
///
/// `vector_table_addr` must point to a validated, 4-byte-aligned Cortex-M0
/// vector table with a valid initial stack pointer and Thumb reset vector.
#[inline]
pub unsafe fn bootload(vector_table_addr: u32) -> ! {
    // SAFETY: caller verified the target slot's MSP and Thumb reset vector.
    unsafe { cortex_m::asm::bootload(vector_table_addr as *const u32) }
}
