//! One-shot `PVAPP003` migration app: replaces legacy `PVSTG003` bootloader
//! (`0x0800_0000..0x0800_0A00`) with immutable Stage-0 `lcm-shim` (`0x0800_0000..0x0800_0100`)
//! and Stage-1 Slot A `lcm-bootloader` (`0x0800_0100..0x0800_0800`).
//!
//! Runs with interrupts disabled inside the legacy `PVSTG003` handoff environment
//! (`HSI32`, `2WS`, `PA2` latched HIGH, `IWDG` 3 s active, GPIO locked).
//! After verifying all 16 pages byte-for-byte, erases page 127 (its own `PVAPP003`
//! manifest) and triggers `SYSRESETREQ` so the new `lcm-bootloader` boots straight
//! into recovery mode waiting for `lcm-app-v0.0.2.lcm` (`PVAPP004`).
#![deny(unsafe_code)]
#![cfg_attr(target_os = "none", no_std, no_main)]

#[cfg(not(all(target_os = "none", feature = "shim-migrator")))]
fn main() {}

#[cfg(all(target_os = "none", feature = "shim-migrator"))]
mod target {
    use hk32f030m::hal::{
        flash::{self, FlashPage, FlashProgramResult, RamcodeReady},
        gpio,
        iwdg::Watchdog,
        system,
    };
    use hk32f030m::regs::{GPIOA_BASE, Pin};
    use hk32f030m::{INITIAL_MSP, MainFlashPage, PAGE_SIZE, SHIM_VECTORS_LEN};
    use lcm_protocol::update::{
        BL_BASE, BL_SIZE, BL_SLOT_A_MAGIC, BOOTLOADER_PAGES_U8, PageIndex, SHIM_MARKER,
        SHIM_PAGES_U8, SHIM_SIZE, verify_bl_slot,
    };

    const LEGACY_APP_MARKER: &[u8; 8] = b"PVAPP003";
    const PA2_BIT: u32 = Pin::<GPIOA_BASE, 2>::new().bit();
    const SHIM_BYTES: &[u8] = include_bytes!(env!("LCM_SHIM_IMAGE_PATH"));
    const BL_BYTES: &[u8] = include_bytes!(env!("LCM_BL_IMAGE_PATH"));
    const SHIM_CRC16: u16 = vesc_protocol::crc16(SHIM_BYTES);
    // Legacy protection covers shim plus Slot A pages 0 through 19.
    const LEGACY_SHIM_BL_WRPR_MASK: u32 = 0x1f;
    const MAX_PAGE_RETRIES: u8 = 4;
    const MAX_MIGRATION_ATTEMPTS: u8 = 3;

    hk32f030m::boot_image!(marker = LEGACY_APP_MARKER, entry = migrate_main);
    mod ramcode {
        hk32f030m::flash_ramcode!();
    }

    #[inline(never)]
    fn verify_embedded_shim() -> bool {
        if SHIM_BYTES.len() < SHIM_VECTORS_LEN + 8 + 2 || SHIM_BYTES.len() > SHIM_SIZE {
            return false;
        }
        let msp = u32::from_le_bytes([SHIM_BYTES[0], SHIM_BYTES[1], SHIM_BYTES[2], SHIM_BYTES[3]]);
        let reset =
            u32::from_le_bytes([SHIM_BYTES[4], SHIM_BYTES[5], SHIM_BYTES[6], SHIM_BYTES[7]]);
        let marker_ok =
            &SHIM_BYTES[SHIM_VECTORS_LEN..SHIM_VECTORS_LEN + 8] == SHIM_MARKER.as_slice();
        let code_start = 0x0800_0000u32 + (SHIM_VECTORS_LEN as u32) + 8;
        let code_end = 0x0800_0000u32 + (SHIM_BYTES.len() as u32) - 2;
        let reset_target = reset & !1;
        msp == INITIAL_MSP
            && marker_ok
            && (reset & 1) == 1
            && reset_target >= code_start
            && reset_target <= code_end
            && vesc_protocol::crc16(SHIM_BYTES) == SHIM_CRC16
    }

    #[inline(never)]
    fn fill_expected_page(dst: &mut [u8; PAGE_SIZE], phys_page: u8) {
        let (src, rel_page) = if phys_page < SHIM_PAGES_U8 {
            (SHIM_BYTES, phys_page)
        } else {
            (BL_BYTES, phys_page - SHIM_PAGES_U8)
        };
        let start = usize::from(rel_page) * PAGE_SIZE;
        let mut i = 0usize;
        while i < PAGE_SIZE {
            dst[i] = src.get(start + i).copied().unwrap_or(0xff);
            i += 1;
        }
    }

    #[inline(never)]
    fn page_matches(page: MainFlashPage, expected: &[u8; PAGE_SIZE]) -> bool {
        let current = flash::page_bytes(page);
        let mut i = 0usize;
        while i < PAGE_SIZE {
            if current[i] != expected[i] {
                return false;
            }
            i += 1;
        }
        true
    }

    #[inline(never)]
    fn write_page_checked(ramcode: &RamcodeReady, page: MainFlashPage, data: &FlashPage) -> bool {
        let mut attempt = 0u8;
        while attempt < MAX_PAGE_RETRIES {
            attempt += 1;
            Watchdog::pet();
            #[expect(unsafe_code, reason = "invoke .ramcode page writer with IRQs disabled")]
            // SAFETY: IRQs are disabled, `data` is 4-byte aligned in SRAM, and `page` is
            // strictly inside `0..16` (migrated bootloader area) or `127` (our own manifest).
            let res = unsafe {
                ramcode::program_and_verify_main_page(ramcode, page, data.as_halfwords())
            };
            if res == FlashProgramResult::Ok && page_matches(page, &data.bytes) {
                return true;
            }
        }
        false
    }

    #[inline(never)]
    fn slot_a_flash() -> &'static [u8; BL_SIZE] {
        flash::main_flash::<BL_BASE, BL_SIZE>()
    }

    fn migrate_main() -> ! {
        system::disable_interrupts();
        Watchdog::pet();
        // Keep PA2 power latch asserted (BSRR works even when GPIOA is locked).
        gpio::set_pins::<GPIOA_BASE, PA2_BIT>();

        // Abort safely BEFORE touching any flash if inputs or WRPR fail checks.
        if !verify_embedded_shim()
            || BL_BYTES.len() > BL_SIZE
            || verify_bl_slot(BL_BYTES, BL_SLOT_A_MAGIC, BL_BASE, BL_SIZE).is_none()
            || (flash::wrpr() & LEGACY_SHIM_BL_WRPR_MASK) != LEGACY_SHIM_BL_WRPR_MASK
        {
            system::halt();
        }

        #[expect(unsafe_code, reason = "copy .ramcode once into reserved SRAM")]
        // SAFETY: linker reserves disjoint ROM/SRAM ramcode regions.
        let ramcode = unsafe { flash::copy_ramcode() };
        let mut buf = FlashPage::filled(0xff);

        // Program Stage-1 Slot A (pages 2..16) first, then Stage-0 shim (pages 1, 0).
        // NOTE: While migrating off legacy PVSTG003 (which spans pages 0..20), the board
        // cannot boot from power loss from the first page-2 erase until page 1 finishes
        // (~16 page writes, ~1.5-3 s worst-case at 4 MHz flash clock). Page 0 is unchanged
        // on matching vector tables and is skipped by `page_matches`.
        let mut migration_attempt = 0u8;
        let mut migrated = false;
        while migration_attempt < MAX_MIGRATION_ATTEMPTS {
            migration_attempt += 1;
            let mut all_ok = true;

            // Phase 1: Slot A (pages 2..16).
            let mut phys = SHIM_PAGES_U8;
            while phys < BOOTLOADER_PAGES_U8 {
                let Some(page) = MainFlashPage::from_index(phys) else {
                    system::halt();
                };
                fill_expected_page(&mut buf.bytes, phys);
                if !page_matches(page, &buf.bytes) && !write_page_checked(&ramcode, page, &buf) {
                    all_ok = false;
                    break;
                }
                phys += 1;
            }

            if !all_ok {
                continue;
            }

            // Phase 2: Stage-0 shim (page 1, then page 0 last).
            let mut s = SHIM_PAGES_U8;
            while s > 0 {
                s -= 1;
                let Some(page) = MainFlashPage::from_index(s) else {
                    system::halt();
                };
                fill_expected_page(&mut buf.bytes, s);
                if !page_matches(page, &buf.bytes) && !write_page_checked(&ramcode, page, &buf) {
                    all_ok = false;
                    break;
                }
            }

            if !all_ok {
                continue;
            }

            // Phase 3: Full readback verify across all 16 pages + Slot A CRC-16.
            let mut check = 0u8;
            while check < BOOTLOADER_PAGES_U8 {
                let Some(page) = MainFlashPage::from_index(check) else {
                    system::halt();
                };
                fill_expected_page(&mut buf.bytes, check);
                if !page_matches(page, &buf.bytes) {
                    all_ok = false;
                    break;
                }
                check += 1;
            }
            if all_ok && verify_bl_slot(slot_a_flash(), BL_SLOT_A_MAGIC, BL_BASE, BL_SIZE).is_some()
            {
                migrated = true;
                break;
            }
        }

        if !migrated {
            // A failed in-place boot-chain rewrite cannot be rolled back safely. Keep the
            // PVAPP003 manifest intact and stop touching flash; the watchdog will reset
            // the device instead of leaving PA2 latched HIGH while retries run forever.
            system::halt();
        }

        // All 16 pages (0x0800_0000..0x0800_0800) are verified!
        // Erase our own PVAPP003 manifest (page 127) so the new bootloader boots
        // directly into its 90-second recovery window waiting for PVAPP004.
        let erased = FlashPage::filled(0xff);
        let _ = write_page_checked(&ramcode, PageIndex::MANIFEST.flash_page(), &erased);
        system::sys_reset()
    }
}
