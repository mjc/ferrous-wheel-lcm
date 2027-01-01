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
    use hk32f030m::hal::{
        flash::{self, FlashPage, FlashProgramResult, RamcodeReady},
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

    const MAX_RETRIES: u8 = 3;
    const NEW_BL: &[u8] = include_bytes!(env!("LCM_BL_IMAGE_PATH"));

    // Materialize the erased tail once at link time. Only the sealed prefix
    // participates in image validation. Flash programming still reads SRAM.
    const NEW_BL_PADDED: [u8; BL_SIZE] = {
        let mut padded = [0xff; BL_SIZE];
        let mut i = 0;
        while i < BL_SIZE && i < NEW_BL.len() {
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
    const SLOT_A_SPLIT: (SlotAPage, MainFlashPageRange) = match SLOT_A_PAGES.split_first() {
        Some((header, body)) => (SlotAPage(header), body),
        None => panic!("Slot A has no header page"),
    };

    /// A validated physical page within Slot A, never in the immutable shim.
    #[derive(Clone, Copy)]
    struct SlotAPage(MainFlashPage);

    impl SlotAPage {
        #[inline(never)]
        fn matches(self, expected: &[u8; PAGE_SIZE]) -> bool {
            let current = flash::page_bytes(self.0);
            current
                .iter()
                .enumerate()
                .all(|(i, &byte)| byte == expected[i])
        }

        fn write(self, ramcode: &RamcodeReady, data: &FlashPage) -> Result<(), InstallError> {
            write_page(ramcode, self.0, data)
        }
    }

    struct SlotA;

    impl SlotA {
        fn header() -> SlotAPage {
            SLOT_A_SPLIT.0
        }

        fn pages() -> impl ExactSizeIterator<Item = SlotAPage> {
            SLOT_A_PAGES.into_iter().map(SlotAPage)
        }

        fn body_pages() -> impl ExactSizeIterator<Item = SlotAPage> {
            SLOT_A_SPLIT.1.into_iter().map(SlotAPage)
        }
    }

    struct NewImage;

    impl NewImage {
        fn header() -> &'static [u8; PAGE_SIZE] {
            &NEW_BL_PADDED.as_chunks::<PAGE_SIZE>().0[0]
        }

        fn pages() -> impl ExactSizeIterator<Item = &'static [u8; PAGE_SIZE]> {
            NEW_BL_PADDED.as_chunks::<PAGE_SIZE>().0.iter()
        }

        fn body_pages() -> impl ExactSizeIterator<Item = &'static [u8; PAGE_SIZE]> {
            NEW_BL_PADDED.as_chunks::<PAGE_SIZE>().0[1..].iter()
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
    fn fill_erased(dst: &mut core::mem::MaybeUninit<FlashPage>) -> &mut FlashPage {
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

    #[inline(never)]
    #[expect(
        clippy::manual_memcpy,
        reason = "copy_from_slice links a 40-byte larger Thumb image"
    )]
    fn fill_page(dst: &mut [u8; PAGE_SIZE], expected: &[u8; PAGE_SIZE]) {
        for i in 0..PAGE_SIZE {
            dst[i] = expected[i];
        }
    }

    #[repr(u8)]
    enum InstallError {
        RefusedBeforeErase = 1,
        FailedAfterErase = 2,
        InvalidImage = 3,
        NoAttempts = 4,
    }

    #[inline(never)]
    fn write_page(
        ramcode: &RamcodeReady,
        page: MainFlashPage,
        data: &FlashPage,
    ) -> Result<(), InstallError> {
        Watchdog::pet();
        #[expect(unsafe_code, reason = "invoke .ramcode page writer with IRQs disabled")]
        // SAFETY: `page` is validated outside `lcm-shim` (pages 2..16, 16, or 127),
        // `data` is 4-byte aligned in SRAM, and interrupts remain masked.
        let result =
            unsafe { ramcode::program_and_verify_main_page(ramcode, page, data.as_halfwords()) };
        match result {
            FlashProgramResult::Ok => Ok(()),
            FlashProgramResult::RefusedBeforeErase => Err(InstallError::RefusedBeforeErase),
            FlashProgramResult::FailedAfterErase => Err(InstallError::FailedAfterErase),
        }
    }

    fn slot_a_matches_image() -> bool {
        SlotA::pages()
            .zip(NewImage::pages())
            .all(|(page, expected)| page.matches(expected))
    }

    fn install_slot_a_once(
        ramcode: &RamcodeReady,
        header_page: SlotAPage,
        buf_slot: &mut core::mem::MaybeUninit<FlashPage>,
    ) -> Result<(), InstallError> {
        // Invalidate the Slot A header first so a power cut falls back to Slot B.
        let buf = fill_erased(buf_slot);
        header_page.write(ramcode, buf)?;

        // Both iterators have the same compile-time-validated page count.
        SlotA::body_pages()
            .zip(NewImage::body_pages())
            .filter(|&(page, expected)| !page.matches(expected))
            .try_for_each(|(page, expected)| {
                fill_page(&mut buf.bytes, expected);
                page.write(ramcode, buf)
            })?;

        // Commit the header last, then validate the full image before cleanup.
        fill_page(&mut buf.bytes, NewImage::header());
        header_page.write(ramcode, buf)?;
        verify_bl_slot(slot_a_flash(), BL_SLOT_A_MAGIC, BL_BASE, BL_SIZE)
            .map(|_| ())
            .ok_or(InstallError::InvalidImage)
    }

    fn install_slot_a(
        ramcode: &RamcodeReady,
        header_page: SlotAPage,
        buf_slot: &mut core::mem::MaybeUninit<FlashPage>,
    ) -> Result<(), InstallError> {
        let mut last_err = InstallError::NoAttempts;
        for _ in 0..MAX_RETRIES {
            match install_slot_a_once(ramcode, header_page, buf_slot) {
                Ok(()) => return Ok(()),
                Err(err) => last_err = err,
            }
        }
        Err(last_err)
    }

    fn updater_main(reset: ResetEntry) -> ! {
        let board = boot::start(reset);
        boot::arm_watchdog();

        // Never run if the embedded Slot A image itself fails validation.
        if NEW_BL.len() > BL_SIZE
            || verify_bl_slot(
                &NEW_BL_PADDED[..NEW_BL.len()],
                BL_SLOT_A_MAGIC,
                BL_BASE,
                BL_SIZE,
            )
            .is_none()
        {
            boot::park(board);
        }

        #[expect(unsafe_code, reason = "copy .ramcode once into reserved SRAM")]
        // SAFETY: linker reserves disjoint ROM/SRAM ramcode regions.
        let ramcode = unsafe { flash::copy_ramcode() };
        let mut buf_slot = core::mem::MaybeUninit::<FlashPage>::uninit();
        let header_page = SlotA::header();

        let slot_a_matches = slot_a_matches_image();

        // Older bootloaders can launch this updater despite protected Slot A.
        // If a rewrite is needed, retire only our own app manifest when Slot A
        // is valid; the shim then boots Slot A and enters app recovery. Keep
        // Slot B intact when Slot A is invalid, since it may be the only image.
        if !slot_a_matches && flash::wrpr() & BOOTLOADER_WRPR_MASK != BOOTLOADER_WRPR_MASK {
            if verify_bl_slot(slot_a_flash(), BL_SLOT_A_MAGIC, BL_BASE, BL_SIZE).is_none() {
                boot::park(board);
            }
            let buf = fill_erased(&mut buf_slot);
            if write_page(&ramcode, PageIndex::MANIFEST.flash_page(), buf).is_err() {
                boot::park(board);
            }
            system::sys_reset()
        }

        if !slot_a_matches && install_slot_a(&ramcode, header_page, &mut buf_slot).is_err() {
            // Preserve Slot B and let a fresh wake authorize another attempt.
            boot::park(board);
        }

        // Cleanup: erase app manifest (page 127) first, then Slot B header (page 16).
        // Slot A is already valid and always wins over Slot B in `lcm-shim`.
        let buf = fill_erased(&mut buf_slot);
        let _ = write_page(&ramcode, PageIndex::MANIFEST.flash_page(), buf);
        let _ = write_page(&ramcode, PageIndex::FIRST.flash_page(), buf);
        system::sys_reset()
    }
}
