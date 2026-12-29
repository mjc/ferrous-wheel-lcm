//! HK32F030M internal flash 128-byte page erase and halfword programming
//! executed from `.ramcode` in SRAM.
//!
//! Never touches Option Bytes (`FLASH_OPTKEYR` or `OPT*` bits in `FLASH_CR`).
//!
//! Because `lcm.ld` uses `KEEP(*(.ramcode))`, the `.ramcode` programmer is
//! emitted via [`crate::flash_ramcode!`] only in bootloader binaries so
//! dual-slot apps never link `.ramcode` or `FLASH_CTRL` constants.

use super::mmio::read;
use crate::regs::FLASH_WRPR_ADDR;

/// Zero-sized proof that `.ramcode` has been copied from ROM into executable
/// SRAM and synchronized with `DSB` + `ISB`.
#[derive(Debug)]
pub struct RamcodeReady {
    _private: (),
}

const _: () = {
    assert!(core::mem::size_of::<RamcodeReady>() == 0);
};

/// Outcome of a single `.ramcode` main-flash page erase + program attempt.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum FlashProgramResult {
    /// Page erased, programmed, and read-back verified.
    Ok = 0,
    /// Rejected before `FLASH_CR.STRT` was ever set (target flash page untouched).
    RefusedBeforeErase = 1,
    /// Failed after `FLASH_CR.STRT` was asserted (target flash page may be erased/partial).
    FailedAfterErase = 2,
}

/// Read the active-low flash write-protection bitmap (`FLASH_WRPR`).
#[inline]
#[must_use]
pub fn wrpr() -> u32 {
    // SAFETY: `FLASH_WRPR` is a read-only status register.
    unsafe { read(FLASH_WRPR_ADDR) }
}

/// Copy `.ramcode` from ROM into executable SRAM and synchronize instruction
/// pipelines via `cortex_m::asm::{dsb, isb}`, returning [`RamcodeReady`].
///
/// # Safety
///
/// Must be called once at reset when `lcm.ld` defines disjoint `ram_source`,
/// `ram_start`, and `ram_end` symbols before invoking the `.ramcode` programmer.
#[must_use]
pub unsafe fn copy_ramcode() -> RamcodeReady {
    unsafe extern "C" {
        static ram_source: u8;
        static mut ram_start: u8;
        static ram_end: u8;
    }
    let src_addr = (&raw const ram_source).addr();
    let dst_addr = (&raw mut ram_start).addr();
    let n = (&raw const ram_end).addr() - dst_addr;
    // SAFETY: linker reserves disjoint ROM and SRAM regions of identical size;
    // constructing integer-provenance pointers avoids UB from the 1-byte
    // `extern "C"` linker symbols, and volatile byte accesses avoid calls into
    // `__aeabi_memcpy`.
    unsafe {
        let mut i = 0;
        while i < n {
            let byte = core::ptr::without_provenance::<u8>(src_addr + i).read_volatile();
            core::ptr::without_provenance_mut::<u8>(dst_addr + i).write_volatile(byte);
            i += 1;
        }
    }
    cortex_m::asm::dsb();
    cortex_m::asm::isb();
    RamcodeReady { _private: () }
}

/// Emit the `.ramcode` 128-byte page erase + halfword program + volatile
/// readback helper inside a bootloader binary.
///
/// Both the verify entry point and the nested SRAM routine require
/// [`$crate::MainFlashPage`] and `&RamcodeReady`; no raw-address entry point
/// is emitted.
#[macro_export]
macro_rules! flash_ramcode {
    () => {
        /// Erase, program, and read-back verify one validated 128-byte main-flash page,
        /// distinguishing pre-erase refusal from post-erase failure.
        ///
        /// # Safety
        ///
        /// - `page` proves physical alignment and main-flash bounds only; callers
        ///   must still prove `page` belongs to an inactive writable app slot
        ///   (never the bootloader or active slot).
        /// - `data` must live in SRAM and interrupts must be masked.
        #[allow(dead_code)]
        unsafe fn program_and_verify_main_page_status(
            ready: &$crate::hal::flash::RamcodeReady,
            page: $crate::MainFlashPage,
            data: &[u8; $crate::PAGE_SIZE],
        ) -> $crate::hal::flash::FlashProgramResult {
            use $crate::hal::flash::FlashProgramResult;

            // Nested so surrounding firmware code cannot call the SRAM routine directly.
            // SAFETY: copied into executable SRAM (`.ramcode`) before use. This function
            // and inlined helpers must have no calls or constant data references into busy flash,
            // and must NEVER return into flash while `FLASH_SR.BSY` is set.
            #[inline(never)]
            #[unsafe(link_section = ".ramcode")]
            unsafe fn __hk32_program_ramcode(
                _ready: &$crate::hal::flash::RamcodeReady,
                page: $crate::MainFlashPage,
                data: &[u8; $crate::PAGE_SIZE],
            ) -> FlashProgramResult {
                use $crate::hal::mmio::{addr_to_usize, read, write};
                use $crate::memory::{SRAM_BASE, SRAM_END};
                use $crate::regs::{FLASH_CTRL_BASE, IWDG_BASE, IWDG_KEY_RELOAD, flash, iwdg};

                const CR: u32 = FLASH_CTRL_BASE + flash::CR;
                const SR: u32 = FLASH_CTRL_BASE + flash::SR;
                const IWDG_KR: u32 = IWDG_BASE + iwdg::KR;
                const BSY_PET_INTERVAL: u32 = 250_000;

                // Enforce the SRAM-source contract at the RAM execution boundary so
                // flash programming can never read source bytes from busy main flash.
                let src_addr = data.as_ptr().addr();
                if src_addr < addr_to_usize(SRAM_BASE)
                    || src_addr > addr_to_usize(SRAM_END) - $crate::PAGE_SIZE
                {
                    return FlashProgramResult::RefusedBeforeErase;
                }

                // Never return to main flash while `FLASH_SR.BSY` is set.
                // Before erase starts, do NOT pet IWDG so a wedged controller resets
                // cleanly into the intact bootloader. After erase starts, keep petting
                // IWDG from SRAM so a wedged controller never resets into a torn page.
                #[inline(always)]
                unsafe fn wait_idle_pre_erase() {
                    // SAFETY: polling `FLASH_SR.BSY` from SRAM while flash may be busy.
                    while unsafe { read(SR) } & flash::SR_BSY != 0 {}
                }

                #[inline(always)]
                unsafe fn wait_idle_post_erase() {
                    let mut remaining = BSY_PET_INTERVAL;
                    // SAFETY: polling `FLASH_SR.BSY` and reloading `IWDG_KR` from SRAM.
                    while unsafe { read(SR) } & flash::SR_BSY != 0 {
                        if remaining == 0 {
                            unsafe { write(IWDG_KR, IWDG_KEY_RELOAD) };
                            remaining = BSY_PET_INTERVAL;
                        } else {
                            remaining = remaining.wrapping_sub(1);
                        }
                    }
                }

                let dest = page.address();
                // SAFETY: accesses main-flash control registers and validated 128-byte page.
                unsafe {
                    wait_idle_pre_erase();
                    // Clear any stale sticky status flags before unlocking so a
                    // prior failed operation cannot brick subsequent attempts.
                    write(SR, flash::SR_CLEAR_ALL);
                    write(FLASH_CTRL_BASE + flash::KEYR, flash::KEY1);
                    write(FLASH_CTRL_BASE + flash::KEYR, flash::KEY2);
                    // Every post-unlock path flows through the single constant
                    // `CR_LOCK` write below (never read-modify-write forbidden bits).
                    let result = 'flash: {
                        if (read(CR) & flash::CR_UNSAFE_AFTER_UNLOCK) != 0 {
                            break 'flash FlashProgramResult::RefusedBeforeErase;
                        }
                        write(SR, flash::SR_CLEAR_ALL);
                        write(CR, flash::CR_PER);
                        write(FLASH_CTRL_BASE + flash::AR, dest);
                        write(CR, flash::CR_PER | flash::CR_STRT);
                        wait_idle_post_erase();
                        let sr = read(SR);
                        write(CR, 0);
                        if (sr & flash::SR_ERR_MASK) != 0 {
                            break 'flash FlashProgramResult::FailedAfterErase;
                        }
                        const {
                            assert!($crate::PAGE_SIZE.is_multiple_of(2));
                        }
                        let mut offset = 0usize;
                        while offset < $crate::PAGE_SIZE {
                            write(CR, flash::CR_PG);
                            // SAFETY: `PAGE_SIZE` is even and `offset` advances by 2
                            // while `offset < PAGE_SIZE`, so `offset` and `offset + 1`
                            // are in bounds inside verified SRAM.
                            let p = data.as_ptr().add(offset);
                            let word = u16::from_le_bytes([*p, *p.add(1)]);
                            core::ptr::without_provenance_mut::<u16>(
                                addr_to_usize(dest).wrapping_add(offset),
                            )
                            .write_volatile(word);
                            wait_idle_post_erase();
                            let sr = read(SR);
                            write(CR, 0);
                            if (sr & flash::SR_ERR_MASK) != 0 {
                                break 'flash FlashProgramResult::FailedAfterErase;
                            }
                            offset = offset.wrapping_add(2);
                        }
                        FlashProgramResult::Ok
                    };
                    write(CR, flash::CR_LOCK);
                    result
                }
            }

            // SAFETY: caller guarantees inactive writable slot destination and SRAM input.
            match unsafe { __hk32_program_ramcode(ready, page, data) } {
                FlashProgramResult::RefusedBeforeErase => {
                    return FlashProgramResult::RefusedBeforeErase;
                }
                FlashProgramResult::FailedAfterErase => {
                    return FlashProgramResult::FailedAfterErase;
                }
                FlashProgramResult::Ok => {}
            }
            let dest = $crate::hal::mmio::addr_to_usize(page.address());
            let verified = data.iter().enumerate().all(|(i, byte)| {
                // SAFETY: programming finished and the target page is readable.
                unsafe { core::ptr::without_provenance::<u8>(dest + i).read_volatile() == *byte }
            });
            if verified {
                FlashProgramResult::Ok
            } else {
                FlashProgramResult::FailedAfterErase
            }
        }

        /// Erase, program, and read-back verify one validated 128-byte main-flash page.
        ///
        /// # Safety
        ///
        /// Same preconditions as [`program_and_verify_main_page_status`].
        #[allow(dead_code)]
        unsafe fn program_and_verify_main_page(
            ready: &$crate::hal::flash::RamcodeReady,
            page: $crate::MainFlashPage,
            data: &[u8; $crate::PAGE_SIZE],
        ) -> bool {
            // SAFETY: delegates directly with identical safety invariants.
            match unsafe { program_and_verify_main_page_status(ready, page, data) } {
                $crate::hal::flash::FlashProgramResult::Ok => true,
                $crate::hal::flash::FlashProgramResult::RefusedBeforeErase
                | $crate::hal::flash::FlashProgramResult::FailedAfterErase => false,
            }
        }
    };
}
