//! Self-contained Slot B bootloader updater (`FWB2` at `0x0800_0800`).
//!
//! Invoked either by Stage-1 Slot A (`lcm-bootloader`) via the `PVAPP004`
//! manifest or directly by Stage-0 (`lcm-shim`) after a power cut mid-update.
//! Replaces Slot A pages `2..16` (`0x0800_0100..0x0800_0800`) with the embedded
//! `FWBL` image, keeping page 2 invalidated until all other pages verify so
//! `lcm-shim` always falls back to Slot B across any power interruption.
#![deny(unsafe_code)]
#![cfg_attr(target_os = "none", no_std, no_main)]

#[cfg(not(all(target_os = "none", feature = "bl-updater")))]
fn main() {}

#[cfg(all(target_os = "none", feature = "bl-updater"))]
mod target {
    use core::mem::MaybeUninit;

    use hk32f030m::hal::{
        flash::{self, FlashPage, FlashProgramError, RamcodeReady},
        iwdg::Watchdog,
        startup::ResetEntry,
        system,
    };
    use hk32f030m::{MainFlashPage, MainFlashPageRange, PAGE_SIZE};
    use lcm_fw::board::boot;
    use lcm_protocol::update::{
        BL_BASE, BL_SIZE, BL_SLOT_A_MAGIC, BL_SLOT_B_MAGIC, BL_VERSION_CURRENT,
        BOOTLOADER_PAGES_U8, BOOTLOADER_WRPR_MASK, PageIndex, SHIM_PAGES_U8, verify_bl_slot,
    };

    mod ramcode {
        hk32f030m::flash_ramcode!();
    }

    const MAX_ATTEMPTS: u8 = 3;
    const NEW_BL: &[u8] = include_bytes!(env!("LCM_BL_IMAGE_PATH"));

    // Materialize the erased tail once at link time. Only the sealed prefix
    // participates in image validation. Flash programming still reads SRAM.
    static NEW_BL_PADDED: [u8; BL_SIZE] = {
        assert!(NEW_BL.len() <= BL_SIZE);
        let mut padded = [0xff; BL_SIZE];
        let mut i = 0;
        while i < NEW_BL.len() {
            padded[i] = NEW_BL[i];
            i += 1;
        }
        padded
    };

    // Validate the Slot A contiguous page range and split at compile time.
    const SLOT_A_PAGES: MainFlashPageRange = {
        let Some(range) = MainFlashPageRange::from_indices(SHIM_PAGES_U8, BOOTLOADER_PAGES_U8)
        else {
            panic!("Slot A range outside main flash");
        };
        assert!(BL_SIZE.is_multiple_of(PAGE_SIZE));
        assert!(range.len() == BL_SIZE / PAGE_SIZE);
        assert!(range.len() > 1);
        range
    };
    const SLOT_A_SPLIT: (MainFlashPage, MainFlashPageRange) = match SLOT_A_PAGES.split_first() {
        Some(split) => split,
        None => panic!("Slot A has no header page"),
    };

    /// A validated Slot A destination paired with its replacement bytes.
    #[derive(Clone, Copy)]
    struct SlotAPage {
        target: MainFlashPage,
        contents: &'static [u8; PAGE_SIZE],
    }

    impl SlotAPage {
        fn header() -> Self {
            Self {
                target: SLOT_A_SPLIT.0,
                contents: &NEW_BL_PADDED.as_chunks::<PAGE_SIZE>().0[0],
            }
        }

        fn body() -> impl Iterator<Item = Self> {
            let (_, body) = SLOT_A_SPLIT;
            body.into_iter()
                .zip(&NEW_BL_PADDED.as_chunks::<PAGE_SIZE>().0[1..])
                .map(|(target, contents)| Self { target, contents })
        }

        #[inline(never)]
        fn is_current(self) -> bool {
            flash::page_bytes(self.target).iter().eq(self.contents)
        }

        // Share the SRAM staging copy between the header and body writes.
        #[inline(never)]
        fn program(
            self,
            ramcode: &RamcodeReady,
            buf: &mut FlashPage,
        ) -> Result<(), FlashProgramError> {
            for (dst, &byte) in buf.bytes.iter_mut().zip(self.contents) {
                *dst = byte;
            }
            write_page(ramcode, self.target, buf)
        }
    }

    hk32f030m::boot_bl_image!(
        magic = BL_SLOT_B_MAGIC,
        bl_version = BL_VERSION_CURRENT,
        app_start_page = BOOTLOADER_PAGES_U8,
        entry = updater_main,
    );

    #[inline(never)]
    fn slot_a_flash() -> &'static [u8; BL_SIZE] {
        flash::main_flash::<BL_BASE, BL_SIZE>()
    }

    #[inline(never)]
    fn fill_erased(dst: &mut MaybeUninit<FlashPage>) -> &mut FlashPage {
        let words = dst.as_mut_ptr().cast::<u32>();
        let mut i = 0usize;
        #[expect(
            unsafe_code,
            clippy::multiple_unsafe_ops_per_block,
            reason = "volatile word init avoids __aeabi_memset*"
        )]
        // SAFETY: `FlashPage` is repr(C, align(4)) plain-byte storage of PAGE_SIZE bytes,
        // so the pointer is aligned and PAGE_SIZE is a multiple of the written u32 size.
        unsafe {
            while i < PAGE_SIZE / core::mem::size_of::<u32>() {
                words.add(i).write_volatile(u32::MAX);
                i += 1;
            }
            &mut *dst.as_mut_ptr()
        }
    }

    enum InstallError {
        Flash,
        InvalidImage,
        AttemptsExhausted,
    }

    impl From<FlashProgramError> for InstallError {
        fn from(_: FlashProgramError) -> Self {
            Self::Flash
        }
    }

    #[inline(never)]
    fn write_page(
        ramcode: &RamcodeReady,
        page: MainFlashPage,
        data: &FlashPage,
    ) -> Result<(), FlashProgramError> {
        Watchdog::pet();
        #[expect(unsafe_code, reason = "invoke .ramcode page writer with IRQs disabled")]
        // SAFETY: `page` is validated outside `lcm-shim` (pages 2..16, 16, or 127),
        // `data` is 4-byte aligned in SRAM, and interrupts remain masked.
        unsafe {
            ramcode::program_and_verify_main_page(ramcode, page, data.as_halfwords())
        }
    }

    fn install_slot_a_once(
        ramcode: &RamcodeReady,
        buf_slot: &mut MaybeUninit<FlashPage>,
    ) -> Result<(), InstallError> {
        // Invalidate the Slot A header first so a power cut falls back to Slot B.
        let header = SlotAPage::header();
        let buf = fill_erased(buf_slot);
        write_page(ramcode, header.target, buf)?;

        // Both iterators have the same compile-time-validated page count.
        SlotAPage::body()
            .filter(|page| !page.is_current())
            .try_for_each(|page| page.program(ramcode, buf))?;

        // Commit the header last, then validate the full image before cleanup.
        header.program(ramcode, buf)?;
        verify_bl_slot(slot_a_flash(), BL_SLOT_A_MAGIC, BL_BASE, BL_SIZE)
            .map(|_| ())
            .ok_or(InstallError::InvalidImage)
    }

    fn install_slot_a(
        ramcode: &RamcodeReady,
        buf_slot: &mut MaybeUninit<FlashPage>,
    ) -> Result<(), InstallError> {
        (0..MAX_ATTEMPTS)
            .any(|_| install_slot_a_once(ramcode, buf_slot).is_ok())
            .then_some(())
            .ok_or(InstallError::AttemptsExhausted)
    }

    enum Cleanup {
        ManifestOnly,
        ManifestAndUpdater,
    }

    impl Cleanup {
        fn finish(
            self,
            ramcode: &RamcodeReady,
            buf_slot: &mut MaybeUninit<FlashPage>,
        ) -> Result<(), InstallError> {
            // The manifest goes first. If Slot A was already current or has just
            // been installed, the shim prefers it and both erases are best-effort.
            let buf = fill_erased(buf_slot);
            let manifest = write_page(ramcode, PageIndex::MANIFEST.flash_page(), buf);
            match self {
                Self::ManifestOnly => manifest.map_err(InstallError::from),
                Self::ManifestAndUpdater => {
                    let _ = write_page(ramcode, PageIndex::FIRST.flash_page(), buf);
                    Ok(())
                }
            }
        }
    }

    fn prepare_slot_a(
        ramcode: &RamcodeReady,
        buf_slot: &mut MaybeUninit<FlashPage>,
    ) -> Result<Cleanup, InstallError> {
        if slot_a_flash().iter().eq(&NEW_BL_PADDED) {
            return Ok(Cleanup::ManifestAndUpdater);
        }

        // A protected Slot A must already be bootable before retiring the
        // app manifest. The shim can then boot Slot A into app recovery.
        if flash::wrpr() & BOOTLOADER_WRPR_MASK != BOOTLOADER_WRPR_MASK {
            verify_bl_slot(slot_a_flash(), BL_SLOT_A_MAGIC, BL_BASE, BL_SIZE)
                .ok_or(InstallError::InvalidImage)?;
            return Ok(Cleanup::ManifestOnly);
        }

        install_slot_a(ramcode, buf_slot)?;
        Ok(Cleanup::ManifestAndUpdater)
    }

    fn update_slot_a() -> Result<(), InstallError> {
        let (embedded, _) = NEW_BL_PADDED.split_at(NEW_BL.len());
        verify_bl_slot(embedded, BL_SLOT_A_MAGIC, BL_BASE, BL_SIZE)
            .ok_or(InstallError::InvalidImage)?;

        #[expect(unsafe_code, reason = "copy .ramcode once into reserved SRAM")]
        // SAFETY: linker reserves disjoint ROM/SRAM ramcode regions.
        let ramcode = unsafe { flash::copy_ramcode() };
        let mut buf_slot = MaybeUninit::uninit();

        let cleanup = prepare_slot_a(&ramcode, &mut buf_slot)?;
        cleanup.finish(&ramcode, &mut buf_slot)
    }

    fn updater_main(reset: ResetEntry) -> ! {
        let board = boot::start(reset);
        boot::arm_watchdog();
        match update_slot_a() {
            Ok(()) => system::sys_reset(),
            Err(_) => boot::park(board),
        }
    }
}
