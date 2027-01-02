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
        flash::{self, FlashPage, FlashProgramError, MainFlash, RamcodeReady},
        iwdg::Watchdog,
        startup::ResetEntry,
        system,
    };
    use hk32f030m::{MainFlashPage, PAGE_SIZE};
    use lcm_fw::board::boot::{self, SlotInstall};
    use lcm_protocol::update::{
        BL_BASE, BL_SIZE, BL_VERSION_CURRENT, BOOTLOADER_PAGES_U8, BOOTLOADER_WRPR_MASK, PageIndex,
        ResidentBootloader, SlotBodyPage, StagedUpdater,
    };

    use ramcode::PageOperation;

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

    #[derive(Clone, Copy)]
    struct ImagePage(&'static [u8; PAGE_SIZE]);

    impl ImagePage {
        fn header() -> Self {
            Self(&NEW_BL_PADDED.as_chunks::<PAGE_SIZE>().0[0])
        }

        fn body() -> impl Iterator<Item = Self> {
            NEW_BL_PADDED.as_chunks::<PAGE_SIZE>().0[1..]
                .iter()
                .map(Self)
        }

        #[inline(never)]
        fn is_current(self, flash: &MainFlash, page: SlotBodyPage<BL_BASE>) -> bool {
            flash.page(page.flash_page()).iter().eq(self.0)
        }

        // Share the SRAM staging copy between the header and body writes.
        #[inline(never)]
        fn program(
            self,
            flash: &mut MainFlash,
            page: MainFlashPage,
            ramcode: &RamcodeReady,
        ) -> Result<(), FlashProgramError> {
            let staged = FlashPage { bytes: *self.0 };
            apply(flash, ramcode, page, PageOperation::Program(&staged))
        }
    }

    hk32f030m::boot_bl_image!(
        magic = StagedUpdater::MAGIC,
        bl_version = BL_VERSION_CURRENT,
        app_start_page = BOOTLOADER_PAGES_U8,
        entry = updater_main,
    );

    #[inline(never)]
    fn slot_a_flash(flash: &MainFlash) -> &[u8; BL_SIZE] {
        flash.region::<BL_BASE, BL_SIZE>()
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
    fn apply(
        flash: &mut MainFlash,
        ramcode: &RamcodeReady,
        page: MainFlashPage,
        operation: PageOperation<'_>,
    ) -> Result<(), FlashProgramError> {
        Watchdog::pet();
        #[expect(unsafe_code, reason = "invoke the SRAM writer with IRQs disabled")]
        // SAFETY: only Slot A, the updater header and the manifest are targets.
        // Program data is staged on the stack and interrupts remain masked.
        unsafe {
            ramcode::replace_and_verify_main_page(flash, ramcode, page, operation)
        }
    }

    fn install_slot_a_once(
        flash: &mut MainFlash,
        ramcode: &RamcodeReady,
    ) -> Result<(), InstallError> {
        // Invalidate the Slot A header first so a power cut falls back to Slot B.
        let install = SlotInstall::<BL_BASE>::begin(|page| {
            apply(flash, ramcode, page, PageOperation::Erase)
        })?;

        let mut images = ImagePage::body();
        let body = install.write_body(|page| -> Result<(), InstallError> {
            let image = images.next().ok_or(InstallError::InvalidImage)?;
            if !image.is_current(flash, page) {
                image.program(flash, page.flash_page(), ramcode)?;
            }
            Ok(())
        })?;

        // Commit the header last, then validate the full image before cleanup.
        body.commit(|target| ImagePage::header().program(flash, target, ramcode))?;
        ResidentBootloader::verify(slot_a_flash(flash))
            .map(|_| ())
            .ok_or(InstallError::InvalidImage)
    }

    fn install_slot_a(flash: &mut MainFlash, ramcode: &RamcodeReady) -> Result<(), InstallError> {
        (0..MAX_ATTEMPTS)
            .any(|_| install_slot_a_once(flash, ramcode).is_ok())
            .then_some(())
            .ok_or(InstallError::AttemptsExhausted)
    }

    enum Cleanup {
        ManifestOnly,
        ManifestAndUpdater,
    }

    impl Cleanup {
        fn finish(self, flash: &mut MainFlash, ramcode: &RamcodeReady) -> Result<(), InstallError> {
            // The manifest goes first. If Slot A was already current or has just
            // been installed, the shim prefers it and both erases are best-effort.
            let manifest = apply(
                flash,
                ramcode,
                PageIndex::MANIFEST.flash_page(),
                PageOperation::Erase,
            );
            match self {
                Self::ManifestOnly => manifest.map_err(InstallError::from),
                Self::ManifestAndUpdater => {
                    let _ = apply(
                        flash,
                        ramcode,
                        PageIndex::FIRST.flash_page(),
                        PageOperation::Erase,
                    );
                    Ok(())
                }
            }
        }
    }

    fn prepare_slot_a(
        flash: &mut MainFlash,
        ramcode: &RamcodeReady,
    ) -> Result<Cleanup, InstallError> {
        let current = slot_a_flash(flash);
        if current.iter().eq(&NEW_BL_PADDED) {
            return Ok(Cleanup::ManifestAndUpdater);
        }

        // A protected Slot A must already be bootable before retiring the
        // app manifest. The shim can then boot Slot A into app recovery.
        if flash::wrpr() & BOOTLOADER_WRPR_MASK != BOOTLOADER_WRPR_MASK {
            ResidentBootloader::verify(current).ok_or(InstallError::InvalidImage)?;
            return Ok(Cleanup::ManifestOnly);
        }

        install_slot_a(flash, ramcode)?;
        Ok(Cleanup::ManifestAndUpdater)
    }

    fn update_slot_a(flash: &mut MainFlash) -> Result<(), InstallError> {
        let (embedded, _) = NEW_BL_PADDED.split_at(NEW_BL.len());
        ResidentBootloader::verify(embedded).ok_or(InstallError::InvalidImage)?;

        #[expect(unsafe_code, reason = "copy .ramcode once into reserved SRAM")]
        // SAFETY: linker reserves disjoint ROM/SRAM ramcode regions.
        let ramcode = unsafe { flash::copy_ramcode() };

        let cleanup = prepare_slot_a(flash, &ramcode)?;
        cleanup.finish(flash, &ramcode)
    }

    fn updater_main(reset: ResetEntry) -> ! {
        let mut board = boot::start(reset);
        boot::arm_watchdog();
        match update_slot_a(board.flash()) {
            Ok(()) => system::sys_reset(),
            Err(_) => boot::park(board),
        }
    }
}
