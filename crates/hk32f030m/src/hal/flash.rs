//! HK32F030M internal flash 128-byte page erase and halfword programming
//! executed from `.ramcode` in SRAM.
//!
//! Never touches Option Bytes (`FLASH_OPTKEYR` or `OPT*` bits in `FLASH_CR`).
//!
//! Because `lcm.ld` uses `KEEP(*(.ramcode))`, the `.ramcode` programmer is
//! emitted via [`crate::flash_ramcode!`] only in bootloader binaries so
//! apps never link `.ramcode` or `FLASH_CTRL` constants.

use super::mmio::read;
#[cfg(target_pointer_width = "32")]
use crate::MainFlashPage;
use crate::memory::PAGE_SIZE;
#[cfg(target_pointer_width = "32")]
use crate::memory::{FLASH_BASE, FLASH_SIZE};
use crate::regs::FLASH_WRPR_ADDR;

/// 4-byte aligned 128-byte main-flash page buffer safe to view as halfwords.
#[repr(C, align(4))]
#[derive(Clone, Copy, Debug)]
pub struct FlashPage {
    /// Raw page bytes (aligned to 4 bytes so halfword and word views never fault).
    pub bytes: [u8; PAGE_SIZE],
}

impl FlashPage {
    /// Create a page buffer filled with `byte` (e.g. `0xff` for erased flash).
    #[inline]
    #[must_use]
    pub const fn filled(byte: u8) -> Self {
        Self {
            bytes: [byte; PAGE_SIZE],
        }
    }

    /// View the 4-byte aligned page bytes as 64 halfwords for `.ramcode` programming.
    #[inline]
    #[must_use]
    pub const fn as_halfwords(&self) -> &[u16; PAGE_SIZE / 2] {
        const {
            assert!(core::mem::align_of::<Self>() >= core::mem::align_of::<u16>());
            assert!(core::mem::size_of::<Self>() == core::mem::size_of::<[u16; PAGE_SIZE / 2]>());
        }
        // SAFETY: `Self` is `#[repr(C, align(4))]` plain bytes of exact size `PAGE_SIZE`.
        unsafe { &*core::ptr::from_ref(self).cast::<[u16; PAGE_SIZE / 2]>() }
    }
}

/// A buffer whose all-`0xff` representation is a valid value.
///
/// # Safety
///
/// Filling all bytes of `Self` with `0xff` must produce a valid value that
/// upholds all invariants required by its safe API.
#[expect(
    unsafe_code,
    reason = "implementations uphold the all-0xff validity contract"
)]
pub unsafe trait AllFfValid: Sized {}

// SAFETY: `FlashPage` contains only a byte array, so every bit pattern is valid.
#[expect(unsafe_code, reason = "FlashPage is plain byte storage")]
unsafe impl AllFfValid for FlashPage {}

/// Initialize an erased-buffer slot with volatile aligned word writes.
///
/// The trait bound restricts this safe initializer to layouts whose unsafe
/// implementation guarantees that the all-`0xff` representation is valid.
#[inline(always)]
pub fn initialize_all_ff<T: AllFfValid>(slot: &mut core::mem::MaybeUninit<T>) -> &mut T {
    use core::mem::{align_of, needs_drop, size_of};

    const {
        assert!(size_of::<T>() >= size_of::<u32>());
        assert!(size_of::<T>().is_multiple_of(size_of::<u32>()));
        assert!(align_of::<T>() >= align_of::<u32>());
        assert!(!needs_drop::<T>());
    }

    let words = slot.as_mut_ptr().cast::<u32>();
    #[expect(
        unsafe_code,
        clippy::multiple_unsafe_ops_per_block,
        reason = "volatile word writes initialize the buffer without a memory-set helper"
    )]
    // SAFETY: the compile-time checks guarantee aligned, in-bounds u32 slots.
    // The trait contract guarantees that the completed all-0xff value is valid.
    unsafe {
        // A nonempty buffer lets Thumb-1 branch on the decrement alone. A range
        // loop emits a second zero check and costs four bytes in Stage 1.
        let mut word = 0;
        loop {
            words.add(word).write_volatile(u32::MAX);
            word += 1;
            if word == size_of::<T>() / size_of::<u32>() {
                break;
            }
        }
    }

    #[expect(unsafe_code, reason = "the all-0xff representation is valid for T")]
    // SAFETY: every byte of the slot has been initialized and T's unsafe trait
    // contract guarantees that this representation is a valid value.
    unsafe {
        slot.assume_init_mut()
    }
}

/// Zero-sized proof that `.ramcode` has been copied from ROM into executable
/// SRAM and synchronized with `DSB` + `ISB`.
#[derive(Debug)]
pub struct RamcodeReady {
    _private: (),
}

const _: () = {
    assert!(core::mem::size_of::<RamcodeReady>() == 0);
};

/// Failure to erase, program, or verify a main-flash page.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum FlashProgramError {
    /// Rejected before `FLASH_CR.STRT` was ever set (target flash page untouched).
    RefusedBeforeErase = 1,
    /// Failed after `FLASH_CR.STRT` was asserted (target page may be erased or partial).
    FailedAfterErase = 2,
}

/// Read the active-low flash write-protection bitmap (`FLASH_WRPR`).
#[inline]
#[must_use]
pub fn wrpr() -> u32 {
    // SAFETY: `FLASH_WRPR` is a read-only status register.
    unsafe { read(FLASH_WRPR_ADDR) }
}

/// Borrow a validated 128-byte main-flash page as `&[u8; PAGE_SIZE]`.
#[cfg(target_pointer_width = "32")]
#[inline]
#[must_use]
pub fn page_bytes(page: MainFlashPage) -> &'static [u8; PAGE_SIZE] {
    // SAFETY: `page` guarantees a 128-byte-aligned page inside contiguous main flash.
    unsafe {
        &*core::ptr::without_provenance::<[u8; PAGE_SIZE]>(super::mmio::addr_to_usize(
            page.address(),
        ))
    }
}

/// Borrow a compile-time bounds-checked main-flash region `[BASE, BASE + N)` as `&[u8; N]`.
#[cfg(target_pointer_width = "32")]
#[expect(
    clippy::inline_always,
    reason = "single-use bootloader helper avoids call overhead and keeps flash within budget"
)]
#[inline(always)]
#[must_use]
pub fn main_flash<const BASE: u32, const N: usize>() -> &'static [u8; N] {
    const {
        let flash_size_u32 = u32::from_ne_bytes(FLASH_SIZE.to_ne_bytes());
        let n_u32 = u32::from_ne_bytes(N.to_ne_bytes());
        assert!(BASE >= FLASH_BASE, "region starts before main flash");
        assert!(N <= FLASH_SIZE, "region larger than main flash");
        assert!(
            BASE - FLASH_BASE <= flash_size_u32 - n_u32,
            "region extends past main flash"
        );
    }
    // SAFETY: `BASE..BASE + N` is verified at compile time to lie inside main flash.
    unsafe { &*core::ptr::without_provenance::<[u8; N]>(super::mmio::addr_to_usize(BASE)) }
}

/// Borrow a compile-time bounds- and alignment-checked main-flash page as `&FlashPage`.
#[cfg(target_pointer_width = "32")]
#[expect(
    clippy::inline_always,
    reason = "single-use bootloader helper avoids call overhead and keeps flash within budget"
)]
#[inline(always)]
#[must_use]
pub fn main_flash_page<const BASE: u32>() -> &'static FlashPage {
    const {
        assert!(
            BASE.is_multiple_of(4),
            "flash page address must be 4-byte aligned"
        );
        let flash_size_u32 = u32::from_ne_bytes(FLASH_SIZE.to_ne_bytes());
        let page_size_u32 = u32::from_ne_bytes(PAGE_SIZE.to_ne_bytes());
        assert!(BASE >= FLASH_BASE, "page starts before main flash");
        assert!(
            BASE - FLASH_BASE <= flash_size_u32 - page_size_u32,
            "page extends past main flash"
        );
    }
    // SAFETY: `BASE..BASE + PAGE_SIZE` is 4-byte aligned and inside main flash.
    unsafe { &*core::ptr::without_provenance::<FlashPage>(super::mmio::addr_to_usize(BASE)) }
}

/// Copy `.ramcode` from ROM into executable SRAM (`SRAM_BASE`, 256 B max as asserted
/// by the linker scripts) and synchronize instruction pipelines via `DSB` + `ISB`.
///
/// # Safety
///
/// Must be called once at reset when the linker script defines `ram_source` and
/// reserves the first 256 bytes of SRAM (`0x2000_0000..0x2000_0100`) for `.ramcode`.
/// Reads a fixed 256 bytes starting at `ram_source`, so the linker must also place
/// at least 256 readable flash bytes at and after `ram_source` (true for every
/// bootloader/updater/migrator image).
#[must_use]
pub unsafe fn copy_ramcode() -> RamcodeReady {
    unsafe extern "C" {
        static ram_source: u32;
    }
    let src_addr = (&raw const ram_source).addr();
    let dst_addr = super::mmio::addr_to_usize(crate::memory::SRAM_BASE);
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "paired volatile read/write copying .ramcode words into SRAM"
    )]
    // SAFETY: linker reserves 4-byte aligned `.ramcode` (<= 256 B) in ROM and at
    // `SRAM_BASE`; 64 volatile word copies avoid `__aeabi_memcpy` and drop `ram_start`/
    // `ram_end` literal pool entries.
    unsafe {
        let mut i = 0usize;
        while i < 256 {
            let word = core::ptr::without_provenance::<u32>(src_addr + i).read_volatile();
            core::ptr::without_provenance_mut::<u32>(dst_addr + i).write_volatile(word);
            i += 4;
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
/// [`crate::MainFlashPage`] and `&RamcodeReady`. Invoke this macro in a private
/// module to keep the page writer and its imports local to the bootloader.
#[macro_export]
macro_rules! flash_ramcode {
    () => {
        use $crate::{
            MainFlashPage, PAGE_SIZE,
            hal::{
                flash::{FlashProgramError, RamcodeReady},
                mmio::{addr_to_usize, read, write},
            },
            memory::{SRAM_BASE, SRAM_END},
            regs::{FLASH_CTRL_BASE, IWDG_BASE, IWDG_KEY_RELOAD, flash, iwdg},
        };

        /// Erase, program, and read-back verify one validated 128-byte main-flash page,
        /// distinguishing pre-erase refusal from post-erase failure.
        ///
        /// Taking `&[u16; PAGE_SIZE / 2]` guarantees halfword alignment at compile time
        /// so `.ramcode` uses a single `ldrh` instead of two byte loads and shifts.
        ///
        /// # Safety
        ///
        /// - `page` proves physical alignment and main-flash bounds only; callers
        ///   must still prove `page` belongs to a writable app region
        ///   (never the bootloader).
        /// - `data` must live in SRAM and interrupts must be masked.
        pub(super) unsafe fn program_and_verify_main_page(
            ready: &RamcodeReady,
            page: MainFlashPage,
            data: &[u16; PAGE_SIZE / 2],
        ) -> Result<(), FlashProgramError> {
            // Keep the C ABI status inside the SRAM call boundary.
            #[repr(u8)]
            enum RamStatus {
                Ok = 0,
                RefusedBeforeErase = 1,
                FailedAfterErase = 2,
            }

            // Nested so surrounding firmware code cannot call the SRAM routine directly.
            // SAFETY: copied into executable SRAM (`.ramcode`) before use. This function
            // and inlined helpers must have no calls or constant data references into busy flash,
            // and must NEVER return into flash while `FLASH_SR.BSY` is set.
            #[inline(never)]
            #[unsafe(link_section = ".ramcode")]
            unsafe extern "C" fn __hk32_program_ramcode(
                page: MainFlashPage,
                data: &[u16; PAGE_SIZE / 2],
            ) -> RamStatus {
                const CR: u32 = FLASH_CTRL_BASE + flash::CR;
                const SR: u32 = FLASH_CTRL_BASE + flash::SR;
                const IWDG_KR: u32 = IWDG_BASE + iwdg::KR;
                const BSY_PET_INTERVAL: u32 = 1 << 18;

                // Enforce the SRAM-source contract at the RAM execution boundary so
                // flash programming can never read source bytes from busy main flash.
                let src_addr = data.as_ptr().addr();
                if src_addr < addr_to_usize(SRAM_BASE)
                    || src_addr > addr_to_usize(SRAM_END) - PAGE_SIZE
                {
                    return RamStatus::RefusedBeforeErase;
                }

                // Never return to main flash while `FLASH_SR.BSY` is set.
                // Before erase starts, do NOT pet IWDG so a wedged controller resets
                // cleanly into the intact bootloader. After erase starts, keep petting
                // IWDG from SRAM so a wedged controller never resets into a torn page.
                #[inline(always)]
                fn wait_idle_pre_erase() -> u32 {
                    loop {
                        // SAFETY: polling `FLASH_SR.BSY` from SRAM while flash may be busy.
                        let sr = unsafe { read(SR) };
                        if sr & flash::SR_BSY == 0 {
                            return sr;
                        }
                    }
                }

                #[inline(always)]
                fn wait_idle_post_erase() -> u32 {
                    let mut polls: u32 = 0;
                    loop {
                        // SAFETY: polling `FLASH_SR.BSY` and reloading `IWDG_KR` from SRAM.
                        let sr = unsafe { read(SR) };
                        if sr & flash::SR_BSY == 0 {
                            return sr;
                        }
                        polls = polls.wrapping_add(1);
                        if polls & (BSY_PET_INTERVAL - 1) == 0 {
                            unsafe { write(IWDG_KR, IWDG_KEY_RELOAD) };
                        }
                    }
                }

                let dest = page.address();
                // SAFETY: accesses main-flash control registers and validated 128-byte page.
                unsafe {
                    let _ = wait_idle_pre_erase();
                    // Clear any stale sticky status flags before unlocking so a
                    // prior failed operation cannot brick subsequent attempts.
                    write(SR, flash::SR_CLEAR_ALL);
                    write(FLASH_CTRL_BASE + flash::KEYR, flash::KEY1);
                    write(FLASH_CTRL_BASE + flash::KEYR, flash::KEY2);
                    // Every post-unlock path flows through the single constant
                    // `CR_LOCK` write below (never read-modify-write forbidden bits).
                    let result = 'flash: {
                        if (read(CR) & flash::CR_UNSAFE_AFTER_UNLOCK) != 0 {
                            break 'flash RamStatus::RefusedBeforeErase;
                        }
                        write(SR, flash::SR_CLEAR_ALL);
                        write(CR, flash::CR_PER);
                        write(FLASH_CTRL_BASE + flash::AR, dest);
                        write(CR, flash::CR_PER | flash::CR_STRT);
                        let sr = wait_idle_post_erase();
                        write(CR, 0);
                        if (sr & flash::SR_ERR_MASK) != 0 {
                            break 'flash RamStatus::FailedAfterErase;
                        }
                        const {
                            assert!(PAGE_SIZE.is_multiple_of(2));
                        }
                        let mut i = 0usize;
                        while i < PAGE_SIZE / 2 {
                            write(CR, flash::CR_PG);
                            // SAFETY: `i < PAGE_SIZE / 2`, `data` is 2-byte aligned in SRAM,
                            // and `dest` is 128-byte aligned main flash.
                            let word = *data.as_ptr().add(i);
                            core::ptr::without_provenance_mut::<u16>(
                                addr_to_usize(dest).wrapping_add(i * 2),
                            )
                            .write_volatile(word);
                            // Halfword programming takes ~50 µs vs ~84 ms for page erase,
                            // so keep the SRAM IWDG pet in the erase wait only.
                            let sr = wait_idle_pre_erase();
                            write(CR, 0);
                            if (sr & flash::SR_ERR_MASK) != 0 {
                                break 'flash RamStatus::FailedAfterErase;
                            }
                            i = i.wrapping_add(1);
                        }
                        RamStatus::Ok
                    };
                    write(CR, flash::CR_LOCK);
                    result
                }
            }

            let _ = ready;
            // Indirect `blx` avoids the 12 B `__Thumbv6MABSLongThunk` veneer for flash -> SRAM `bl`.
            let ram_fn = $crate::hal::system::opaque_fn2(__hk32_program_ramcode);
            // SAFETY: caller guarantees writable app region destination and SRAM input.
            match unsafe { ram_fn(page, data) } {
                RamStatus::Ok => Ok(()),
                RamStatus::RefusedBeforeErase => Err(FlashProgramError::RefusedBeforeErase),
                RamStatus::FailedAfterErase => Err(FlashProgramError::FailedAfterErase),
            }?;

            let mut src = data.as_ptr();
            let mut dst = core::ptr::without_provenance::<u16>(addr_to_usize(page.address()));
            let end = src.wrapping_add(PAGE_SIZE / 2);
            while src != end {
                // SAFETY: programming finished; `dst` spans the 128-byte aligned target flash
                // page and `src` spans `data: &[u16; PAGE_SIZE / 2]`.
                if unsafe { dst.read_volatile() != *src } {
                    return Err(FlashProgramError::FailedAfterErase);
                }
                src = src.wrapping_add(1);
                dst = dst.wrapping_add(1);
            }
            Ok(())
        }
    };
}
