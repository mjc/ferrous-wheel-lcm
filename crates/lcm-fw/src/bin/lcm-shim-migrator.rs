//! One-shot `PVAPP003` migration app: replaces legacy `PVSTG003` bootloader
//! (`0x0800_0000..0x0800_0A00`) with immutable Stage-0 `lcm-shim` (`0x0800_0000..0x0800_0200`)
//! and Stage-1 Slot A `lcm-bootloader` (`0x0800_0200..0x0800_0A00`).
//!
//! Runs with interrupts disabled inside the legacy `PVSTG003` handoff environment
//! (`HSI32`, `2WS`, `PA2` latched HIGH, `IWDG` 3 s active, GPIO locked).
//! After verifying all 20 pages byte-for-byte, erases page 127 (its own `PVAPP003`
//! manifest) and triggers `SYSRESETREQ` so the new `lcm-bootloader` boots straight
//! into recovery mode waiting for `lcm-app-v0.0.2.lcm` (`PVAPP004`).
#![cfg_attr(target_os = "none", no_std, no_main)]

#[cfg(not(all(target_os = "none", feature = "shim-migrator")))]
fn main() {}

#[cfg(all(target_os = "none", feature = "shim-migrator"))]
mod target {
    use hk32f030m::hal::{
        flash::{self, FlashProgramResult, RamcodeReady},
        iwdg::Watchdog,
        mmio, system,
    };
    use hk32f030m::regs::{GPIO_BSRR, GPIOA_BASE, Pin};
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
    const MAX_PAGE_RETRIES: u8 = 4;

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
        // SAFETY: `page` is a validated 128-byte-aligned main flash page.
        let current = unsafe {
            &*core::ptr::without_provenance::<[u8; PAGE_SIZE]>(mmio::addr_to_usize(page.address()))
        };
        let mut i = 0usize;
        while i < PAGE_SIZE {
            if current[i] != expected[i] {
                return false;
            }
            i += 1;
        }
        true
    }

    #[repr(align(2))]
    struct AlignedBuf([u8; PAGE_SIZE]);

    #[inline(never)]
    fn write_page_checked(ramcode: &RamcodeReady, page: MainFlashPage, data: &AlignedBuf) -> bool {
        let mut attempt = 0u8;
        while attempt < MAX_PAGE_RETRIES {
            attempt += 1;
            Watchdog::pet();
            // SAFETY: IRQs are disabled, `data` is 2-byte aligned in SRAM, and `page` is
            // strictly inside `0..20` (migrated bootloader area) or `127` (our own manifest).
            let res = unsafe {
                let halfwords = &*data.0.as_ptr().cast::<[u16; PAGE_SIZE / 2]>();
                ramcode::program_and_verify_main_page(ramcode, page, halfwords)
            };
            if res == FlashProgramResult::Ok && page_matches(page, &data.0) {
                return true;
            }
        }
        false
    }

    #[inline(never)]
    fn slot_a_flash() -> &'static [u8; BL_SIZE] {
        // SAFETY: `BL_BASE..BL_BASE + BL_SIZE` is contiguous main flash.
        unsafe { &*core::ptr::without_provenance::<[u8; BL_SIZE]>(mmio::addr_to_usize(BL_BASE)) }
    }

    fn migrate_main() -> ! {
        system::disable_interrupts();
        Watchdog::pet();
        // Keep PA2 power latch asserted (BSRR works even when GPIOA is locked).
        // SAFETY: GPIOA clock is enabled and PA2 is Output HIGH from PVSTG003.
        unsafe { mmio::write(GPIOA_BASE + GPIO_BSRR, PA2_BIT) };

        // Abort safely BEFORE touching any flash if inputs or WRPR fail checks.
        if !verify_embedded_shim()
            || BL_BYTES.len() > BL_SIZE
            || verify_bl_slot(BL_BYTES, BL_SLOT_A_MAGIC, BL_BASE, BL_SIZE).is_none()
            || (flash::wrpr() & 0x1f) != 0x1f
        {
            system::halt();
        }

        // SAFETY: linker reserves disjoint ROM/SRAM ramcode regions.
        let ramcode = unsafe { flash::copy_ramcode() };
        let mut buf = AlignedBuf([0xffu8; PAGE_SIZE]);

        // Program Stage-1 Slot A (pages 4..20) first, then Stage-0 shim (pages 3, 2, 1, 0).
        // NOTE: While migrating off legacy PVSTG003 (which spans pages 0..15), the board
        // cannot boot from power loss from the first page-4 erase until page 1 finishes
        // (~18 page writes, ~1.5-3 s worst-case at 4 MHz flash clock). Page 0 is unchanged
        // on matching vector tables and is skipped by `page_matches`.
        loop {
            let mut all_ok = true;

            // Phase 1: Slot A (pages 4..20).
            let mut phys = SHIM_PAGES_U8;
            while phys < BOOTLOADER_PAGES_U8 {
                let Some(page) = MainFlashPage::from_index(phys) else {
                    system::halt();
                };
                fill_expected_page(&mut buf.0, phys);
                if !page_matches(page, &buf.0) && !write_page_checked(&ramcode, page, &buf) {
                    all_ok = false;
                }
                phys += 1;
            }

            // Phase 2: Stage-0 shim (pages 3, 2, 1, then page 0 last).
            let mut s = SHIM_PAGES_U8;
            while s > 0 {
                s -= 1;
                let Some(page) = MainFlashPage::from_index(s) else {
                    system::halt();
                };
                fill_expected_page(&mut buf.0, s);
                if !page_matches(page, &buf.0) && !write_page_checked(&ramcode, page, &buf) {
                    all_ok = false;
                }
            }

            // Phase 3: Full readback verify across all 20 pages + Slot A CRC-16.
            let mut check = 0u8;
            while check < BOOTLOADER_PAGES_U8 {
                let Some(page) = MainFlashPage::from_index(check) else {
                    system::halt();
                };
                fill_expected_page(&mut buf.0, check);
                if !page_matches(page, &buf.0) {
                    all_ok = false;
                    break;
                }
                check += 1;
            }
            if all_ok && verify_bl_slot(slot_a_flash(), BL_SLOT_A_MAGIC, BL_BASE, BL_SIZE).is_some()
            {
                break;
            }
        }

        // All 20 pages (0x0800_0000..0x0800_0A00) are verified!
        // Erase our own PVAPP003 manifest (page 127) so the new bootloader boots
        // directly into its 90-second recovery window waiting for PVAPP004.
        let erased = AlignedBuf([0xffu8; PAGE_SIZE]);
        let _ = write_page_checked(&ramcode, PageIndex::MANIFEST.flash_page(), &erased);
        system::sys_reset()
    }
}
