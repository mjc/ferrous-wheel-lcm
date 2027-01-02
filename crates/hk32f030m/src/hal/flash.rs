//! HK32F030M internal flash 128-byte page erase and halfword programming
//! executed from `.ramcode` in SRAM.
//!
//! Never touches Option Bytes (`FLASH_OPTKEYR` or `OPT*` bits in `FLASH_CR`).
//!
//! Because `lcm.ld` uses `KEEP(*(.ramcode))`, the `.ramcode` programmer is
//! emitted via `flash_ramcode!` only in bootloader binaries so
//! apps never link `.ramcode` or `FLASH_CTRL` constants.

#[cfg(target_os = "none")]
use super::mmio::{addr_to_usize, read};
#[cfg(target_os = "none")]
use crate::{FLASH_BASE, FLASH_SIZE, regs::FLASH_WRPR_ADDR};
use crate::{MainFlashPage, PAGE_SIZE};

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
#[cfg(target_os = "none")]
pub fn wrpr() -> u32 {
    // SAFETY: `FLASH_WRPR` is a read-only status register.
    unsafe { read(FLASH_WRPR_ADDR) }
}

/// Unique access to the memory-mapped main flash of this image.
///
/// A read must end before a writer can borrow the flash exclusively.
///
/// ```compile_fail,E0502
/// use hk32f030m::{MainFlashPage, hal::flash::MainFlash};
///
/// fn stale_read(flash: &mut MainFlash, page: MainFlashPage,
///               erase: fn(&mut MainFlash, MainFlashPage)) -> u8 {
///     let bytes = flash.page(page);
///     erase(flash, page);
///     bytes[0]
/// }
/// ```
///
/// Reading again after the operation is valid.
///
/// ```
/// use hk32f030m::{MainFlashPage, hal::flash::MainFlash};
///
/// fn read_back(flash: &mut MainFlash, page: MainFlashPage,
///              erase: fn(&mut MainFlash, MainFlashPage)) -> u8 {
///     erase(flash, page);
///     flash.page(page)[0]
/// }
/// ```
#[derive(Debug)]
pub struct MainFlash {
    _private: (),
}

const _: () = assert!(size_of::<MainFlash>() == 0);

/// # Safety
///
/// The address must be aligned for `T` and its complete extent must be in
/// main flash. Every possible bit pattern there must be valid for `T`.
#[inline]
unsafe fn mapped<T>(_flash: &MainFlash, address: usize) -> &T {
    // SAFETY: the caller checked layout and bounds in the memory-mapped
    // flash. Borrowing the claim keeps that mapping idle and immutable.
    unsafe { &*core::ptr::with_exposed_provenance::<T>(address) }
}

impl MainFlash {
    /// Claim main flash once at image entry.
    ///
    /// # Safety
    ///
    /// Main flash must be mapped, readable and idle. No other claim or
    /// outstanding views may exist. Until handoff, all main-flash writes
    /// must go through this capability, including those from interrupt handlers.
    #[cfg(target_os = "none")]
    #[inline]
    #[must_use]
    pub unsafe fn claim() -> Self {
        Self { _private: () }
    }

    /// Borrow one validated page until the next exclusive flash operation.
    #[inline]
    #[must_use]
    pub fn page(&self, page: MainFlashPage) -> &[u8; PAGE_SIZE] {
        #[cfg(target_pointer_width = "32")]
        let address = usize::from_ne_bytes(page.address().to_ne_bytes());
        #[cfg(target_pointer_width = "64")]
        let address = usize::from_ne_bytes(u64::from(page.address()).to_ne_bytes());
        // SAFETY: MainFlashPage guarantees a complete, readable page of bytes.
        unsafe { mapped(self, address) }
    }
}

#[cfg(target_os = "none")]
impl MainFlash {
    /// Borrow a main-flash region with compile-time bounds checks.
    #[expect(
        clippy::inline_always,
        reason = "keep constant flash addresses in the bootloader caller"
    )]
    #[inline(always)]
    #[must_use]
    pub fn region<const BASE: u32, const N: usize>(&self) -> &[u8; N] {
        const {
            assert!(BASE >= FLASH_BASE, "region starts before main flash");
            assert!(N <= FLASH_SIZE, "region larger than main flash");
            assert!(
                addr_to_usize(BASE - FLASH_BASE) <= FLASH_SIZE - N,
                "region extends past main flash"
            );
        }
        // SAFETY: the entire byte array is in main flash by the checks above.
        unsafe { mapped(self, addr_to_usize(BASE)) }
    }

    /// Borrow a full, word-aligned page from main flash.
    #[inline]
    #[must_use]
    pub fn page_aligned<const BASE: u32>(&self) -> &FlashPage {
        const { assert!(MainFlashPage::try_new(BASE).is_some()) };
        // SAFETY: FlashPage is one page of bytes. Page alignment exceeds its required alignment.
        unsafe { mapped(self, addr_to_usize(BASE)) }
    }

    /// Borrow a slot whose first four words are its aligned header.
    #[inline]
    #[must_use]
    pub fn aligned_slot<const BASE: u32, const N: usize>(&self) -> AlignedSlot<'_> {
        const {
            assert!(BASE.is_multiple_of(4));
            assert!(N >= size_of::<[u32; 4]>());
        }
        let image = self.region::<BASE, N>();
        // SAFETY: the checked image begins with four aligned words. Every
        // bit pattern is valid and both views borrow the same claim.
        let header = unsafe { mapped(self, image.as_ptr().addr()) };
        AlignedSlot { header, image }
    }
}

/// One word-aligned image, including at least four header words.
#[derive(Clone, Copy)]
pub struct AlignedSlot<'a> {
    header: &'a [u32; 4],
    image: &'a [u8],
}

impl<'a> AlignedSlot<'a> {
    /// The complete slot, starting at the header.
    #[inline]
    #[must_use]
    pub const fn image(self) -> &'a [u8] {
        self.image
    }

    /// The first four words of this same slot.
    #[inline]
    #[must_use]
    pub const fn header(self) -> &'a [u32; 4] {
        self.header
    }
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
#[cfg(target_os = "none")]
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
        while i < crate::memory::RAMCODE_MAX_LEN {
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
/// `PageOperation` with exclusive main flash and a separate `RamcodeReady` token.
#[cfg(target_os = "none")]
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
            _flash: &mut $crate::hal::flash::MainFlash,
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
