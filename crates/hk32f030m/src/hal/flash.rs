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

/// Borrow a compile-time bounds- and 4-byte-alignment-checked main-flash region as `&[u32; WORDS]`.
#[cfg(target_pointer_width = "32")]
#[expect(
    clippy::inline_always,
    reason = "keeps Stage-0 aligned header reads inline without linking __aeabi_uread4"
)]
#[inline(always)]
#[must_use]
pub fn main_flash_words<const BASE: u32, const WORDS: usize>() -> &'static [u32; WORDS] {
    const {
        let flash_size_u32 = u32::from_ne_bytes(FLASH_SIZE.to_ne_bytes());
        let bytes = WORDS * core::mem::size_of::<u32>();
        let bytes_u32 = u32::from_ne_bytes(bytes.to_ne_bytes());
        assert!(BASE >= FLASH_BASE, "region starts before main flash");
        assert!(BASE.is_multiple_of(4), "word region must be 4-byte aligned");
        assert!(bytes <= FLASH_SIZE, "region larger than main flash");
        assert!(
            BASE - FLASH_BASE <= flash_size_u32 - bytes_u32,
            "region extends past main flash"
        );
    }
    // SAFETY: `BASE..BASE + WORDS * 4` is verified at compile time to be 4-byte aligned inside main flash.
    unsafe { &*core::ptr::without_provenance::<[u32; WORDS]>(super::mmio::addr_to_usize(BASE)) }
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

/// Emit the SRAM erase/program routine and its flash-resident verification step.
/// Invoke this in a private module so only the owning firmware can issue a
/// `PageOperation` with its `RamcodeReady` token.
#[macro_export]
macro_rules! flash_ramcode {
    () => {
        use $crate::{
            MainFlashPage, PAGE_SIZE,
            hal::{
                flash::{FlashPage, FlashProgramError, RamcodeReady},
                mmio::{addr_to_usize, read, write},
            },
            memory::{SRAM_BASE, SRAM_END},
            regs::{FLASH_CTRL_BASE, flash},
        };

        #[derive(Clone, Copy)]
        pub(super) enum PageOperation<'a> {
            Erase,
            Program(&'a FlashPage),
        }

        /// Erase a page, optionally program it from SRAM, then verify all 128 bytes.
        /// Refusal before erasure leaves the page intact. Any later failure can
        /// leave an erased or partially programmed page.
        ///
        /// # Safety
        ///
        /// Interrupts must be masked. The caller must own the destination page,
        /// which cannot contain active code. Program data must reside in SRAM.
        #[inline(always)]
        pub(super) unsafe fn replace_and_verify_main_page(
            _ready: &RamcodeReady,
            page: MainFlashPage,
            operation: PageOperation<'_>,
        ) -> Result<(), FlashProgramError> {
            // Nested so surrounding firmware code cannot call the SRAM routine directly.
            // SAFETY: copied into executable SRAM (`.ramcode`) before use. This function
            // and inlined helpers must have no calls or constant data references into busy flash,
            // and must NEVER return into flash while `FLASH_SR.BSY` is set.
            #[inline(never)]
            #[unsafe(link_section = ".ramcode")]
            unsafe fn __hk32_flash_ramcode(
                page: MainFlashPage,
                operation: PageOperation<'_>,
            ) -> Result<(), FlashProgramError> {
                const CR: u32 = FLASH_CTRL_BASE + flash::CR;
                const SR: u32 = FLASH_CTRL_BASE + flash::SR;
                const BSY_PET_INTERVAL: u32 = 1 << 18;

                // Never return to main flash while `FLASH_SR.BSY` is set.
                // Before erase starts, do NOT pet IWDG so a wedged controller resets
                // cleanly into the intact bootloader. After erase starts, keep petting
                // IWDG from SRAM so a wedged controller never resets into a torn page.
                #[inline(always)]
                fn wait_idle<const PET_WATCHDOG: bool>() -> u32 {
                    let mut polls = 0u32;
                    loop {
                        // SAFETY: the status register remains readable while flash is busy.
                        let sr = unsafe { read(SR) };
                        if sr & flash::SR_BSY == 0 {
                            return sr;
                        }
                        polls = polls.wrapping_add(1);
                        if PET_WATCHDOG && polls.is_multiple_of(BSY_PET_INTERVAL) {
                            $crate::hal::iwdg::Watchdog::pet();
                        }
                    }
                }

                #[inline(always)]
                fn complete<const PET: bool>() -> Result<(), FlashProgramError> {
                    let sr = wait_idle::<PET>();
                    // SAFETY: the busy flag cleared and the operation is complete.
                    unsafe { write(CR, 0) };
                    (sr & flash::SR_ERR_MASK == 0)
                        .then_some(())
                        .ok_or(FlashProgramError::FailedAfterErase)
                }

                let dest = page.address();
                // SAFETY: accesses main-flash control registers and validated 128-byte page.
                unsafe {
                    let _ = wait_idle::<false>();
                    // Clear any stale sticky status flags before unlocking so a
                    // prior failed operation cannot brick subsequent attempts.
                    write(SR, flash::SR_CLEAR_ALL);
                    write(FLASH_CTRL_BASE + flash::KEYR, flash::KEY1);
                    write(FLASH_CTRL_BASE + flash::KEYR, flash::KEY2);
                    // Every post-unlock path flows through the single constant
                    // `CR_LOCK` write below (never read-modify-write forbidden bits).
                    let execute = || {
                        if (read(CR) & flash::CR_UNSAFE_AFTER_UNLOCK) != 0 {
                            return Err(FlashProgramError::RefusedBeforeErase);
                        }
                        write(SR, flash::SR_CLEAR_ALL);
                        write(CR, flash::CR_PER);
                        write(FLASH_CTRL_BASE + flash::AR, dest);
                        write(CR, flash::CR_PER | flash::CR_STRT);
                        complete::<true>()?;
                        if let PageOperation::Program(source) = operation {
                            let dst = core::ptr::without_provenance_mut::<u16>(addr_to_usize(dest));
                            let words = source.as_halfwords();
                            for offset in 0..words.len() {
                                let word = words[offset];
                                write(CR, flash::CR_PG);
                                // Each halfword fits in the validated destination page.
                                dst.add(offset).write_volatile(word);
                                // Halfword programming takes ~50 µs vs ~84 ms for page erase,
                                // so keep the SRAM IWDG pet in the erase wait only.
                                complete::<false>()?;
                            }
                        }
                        Ok(())
                    };
                    let result = execute();
                    write(CR, flash::CR_LOCK);
                    result
                }
            }

            // Reject a flash-backed source before calling the SRAM routine.
            let sram = addr_to_usize(SRAM_BASE)..=addr_to_usize(SRAM_END) - PAGE_SIZE;
            if let PageOperation::Program(source) = operation
                && !sram.contains(&source.bytes.as_ptr().addr())
            {
                return Err(FlashProgramError::RefusedBeforeErase);
            }

            // Indirect `blx` avoids the 12 B `__Thumbv6MABSLongThunk` veneer for flash -> SRAM `bl`.
            let ram_fn = $crate::hal::system::opaque_fn2(__hk32_flash_ramcode);
            // SAFETY: caller guarantees writable target region, masked interrupts,
            // and the range check above keeps program data wholly in SRAM.
            unsafe { ram_fn(page, operation) }?;
            let dst = core::ptr::without_provenance::<u8>(addr_to_usize(page.address()));
            // Only read flash after the SRAM routine has waited for idle and relocked.
            (0..PAGE_SIZE)
                .all(|i| {
                    // SAFETY: flash is idle and locked and the index stays in this page.
                    let byte = unsafe { dst.add(i).read_volatile() };
                    byte == match operation {
                        PageOperation::Erase => u8::MAX,
                        PageOperation::Program(source) => source.bytes[i],
                    }
                })
                .then_some(())
                .ok_or(FlashProgramError::FailedAfterErase)
        }
    };
}
