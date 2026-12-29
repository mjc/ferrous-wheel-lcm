//! Shared one-shot migrator that installs the compact Stage 0 image over a legacy slot.
#![allow(unexpected_cfgs)]
#![cfg_attr(
    not(test),
    deny(
        clippy::as_conversions,
        clippy::cast_lossless,
        clippy::cast_possible_truncation,
        clippy::cast_possible_wrap,
        clippy::cast_sign_loss
    )
)]

#[cfg(target_os = "none")]
mod target {
    use hk32f030m::hal::{flash, iwdg::Watchdog, system};
    use hk32f030m::{FLASH_BASE, INITIAL_MSP, MainFlashPage, PAGE_SIZE};
    use lcm_fw::recovery::APP_MARKER;
    use lcm_protocol::stage0::{APP_BASE, STAGE0_MARKER, STAGE0_PAGES_U8, STAGE0_SIZE};

    #[cfg(all(not(stage0_migrate_image), not(debug_assertions)))]
    compile_error!(
        "release migrator builds require `--cfg stage0_migrate_image` with LCM_STAGE0_MIGRATE_BIN"
    );

    #[cfg(stage0_migrate_image)]
    const STAGE0_IMAGE: &[u8; STAGE0_SIZE] = include_bytes!(env!("LCM_STAGE0_MIGRATE_BIN"));
    #[cfg(not(stage0_migrate_image))]
    const STAGE0_IMAGE: &[u8; STAGE0_SIZE] = &[0xff; STAGE0_SIZE];

    const STAGE0_BASE: u32 = FLASH_BASE;
    const STAGE0_END: u32 = APP_BASE;
    // Reset vector must land strictly past the 192-byte vector table + 8-byte STAGE0_MARKER.
    const RESET_MIN: u32 = STAGE0_BASE + 0x00c8;
    const PAGE_WRITE_RETRIES: u8 = 3;

    hk32f030m::boot_image!(marker = APP_MARKER, entry = migrate_main);
    hk32f030m::flash_ramcode!();

    /// Pre-erase rejection: stop petting the inherited `IWDG` so the legacy loader
    /// automatically rolls back to the previous working slot after ~3 seconds.
    fn fail_before_erase() -> ! {
        loop {
            hk32f030m::cortex_m::asm::nop();
        }
    }

    /// Post-erase failure: halt without resetting into a partially rewritten loader.
    fn fail_post_erase() -> ! {
        loop {
            Watchdog::pet();
            hk32f030m::cortex_m::asm::nop();
        }
    }

    fn word(offset: usize) -> u32 {
        let mut value = 0u32;
        for (index, byte) in STAGE0_IMAGE.iter().skip(offset).take(4).enumerate() {
            value |= u32::from(*byte) << (index * 8);
        }
        value
    }

    fn valid_image() -> Option<u16> {
        let msp = word(0);
        let reset = word(4);
        let marker_offset = hk32f030m::VECTORS_LEN;
        let marker_ok = STAGE0_IMAGE
            .iter()
            .skip(marker_offset)
            .take(STAGE0_MARKER.len())
            .copied()
            .eq(STAGE0_MARKER.iter().copied());
        let crc = lcm_protocol::crc(STAGE0_IMAGE);
        let non_erased = STAGE0_IMAGE
            .iter()
            .skip(marker_offset + STAGE0_MARKER.len())
            .any(|byte| *byte != 0xff);
        (msp == INITIAL_MSP
            && reset & 1 != 0
            && (reset & !1) >= RESET_MIN
            && (reset & !1) < STAGE0_END
            && marker_ok
            && non_erased)
            .then_some(crc)
    }

    fn page_matches_flash(page: MainFlashPage, expected: &[u8; PAGE_SIZE]) -> bool {
        let base = hk32f030m::hal::mmio::addr_to_usize(page.address());
        for (i, &byte) in expected.iter().enumerate() {
            // SAFETY: `page` is a validated 128-byte aligned main-flash page.
            let actual = unsafe { core::ptr::without_provenance::<u8>(base + i).read_volatile() };
            if actual != byte {
                return false;
            }
        }
        true
    }

    fn copy_page_to_sram(src: &[u8; PAGE_SIZE], dst: &mut [u8; PAGE_SIZE]) {
        let dst_ptr = dst.as_mut_ptr();
        for (i, &byte) in src.iter().enumerate() {
            // SAFETY: `i < PAGE_SIZE` and volatile stores force an actual SRAM copy
            // so LLVM cannot substitute the main-flash `STAGE0_IMAGE` pointer.
            unsafe { dst_ptr.add(i).write_volatile(byte) };
        }
    }

    fn migrate_main() -> ! {
        system::disable_interrupts();
        // SAFETY: reset entry and linker script reserve the RAM execution region.
        let ramcode = unsafe { flash::copy_ramcode() };
        let expected_crc = match valid_image() {
            Some(crc) => crc,
            None => fail_before_erase(),
        };
        // Require ALL 128 pages (Stage 0 AND the full Stage 1 app region) to be writable
        // before erasing a single byte, preventing partial-WRPR lockouts like `0xffff_ffdf`.
        if flash::wrpr() != u32::MAX {
            fail_before_erase();
        }

        let mut erased_any = false;
        let mut sram_page = [0u8; PAGE_SIZE];
        for (page_index, bytes) in STAGE0_IMAGE
            .as_chunks::<PAGE_SIZE>()
            .0
            .iter()
            .enumerate()
            .take(usize::from(STAGE0_PAGES_U8))
        {
            let Ok(page_index) = u8::try_from(page_index) else {
                if erased_any {
                    fail_post_erase();
                } else {
                    fail_before_erase();
                }
            };
            let Some(page) = MainFlashPage::from_index(page_index) else {
                if erased_any {
                    fail_post_erase();
                } else {
                    fail_before_erase();
                }
            };
            // Skip identical pages (notably page 0 when vectors match v0.0.1) to minimize exposure.
            if page_matches_flash(page, bytes) {
                Watchdog::pet();
                continue;
            }
            copy_page_to_sram(bytes, &mut sram_page);
            let sram_ref = core::hint::black_box(&sram_page);
            let mut written = false;
            for _ in 0..PAGE_WRITE_RETRIES {
                Watchdog::pet();
                // SAFETY: `page` is in Stage 0, `sram_ref` lives in SRAM, and `.ramcode` runs from SRAM.
                match unsafe { program_and_verify_main_page_status(&ramcode, page, sram_ref) } {
                    flash::FlashProgramResult::Ok => {
                        erased_any = true;
                        written = true;
                        break;
                    }
                    flash::FlashProgramResult::RefusedBeforeErase => {
                        if !erased_any {
                            fail_before_erase();
                        }
                    }
                    flash::FlashProgramResult::FailedAfterErase => {
                        erased_any = true;
                    }
                }
            }
            if !written {
                fail_post_erase();
            }
            Watchdog::pet();
        }

        let mut crc = 0u16;
        for (i, expected) in STAGE0_IMAGE.iter().enumerate() {
            // SAFETY: range is the verified Stage 0 flash interval.
            let actual = unsafe {
                core::ptr::without_provenance::<u8>(
                    hk32f030m::hal::mmio::addr_to_usize(STAGE0_BASE) + i,
                )
                .read_volatile()
            };
            if actual != *expected {
                fail_post_erase();
            }
            crc = vesc_protocol::crc16_update(crc, &[actual]);
        }
        if crc != expected_crc {
            fail_post_erase();
        }
        system::sys_reset()
    }
}
