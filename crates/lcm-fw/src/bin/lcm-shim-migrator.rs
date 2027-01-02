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
        flash::{self, FlashPage, RamcodeReady},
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
    use ramcode::PageOperation;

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

    fn fill_expected_page(dst: &mut [u8; PAGE_SIZE], phys_page: u8) {
        let (src, rel_page) = if phys_page < SHIM_PAGES_U8 {
            (SHIM_BYTES, phys_page)
        } else {
            (BL_BYTES, phys_page - SHIM_PAGES_U8)
        };
        let start = usize::from(rel_page) * PAGE_SIZE;
        for (i, byte) in dst.iter_mut().enumerate() {
            *byte = src.get(start + i).copied().unwrap_or(0xff);
        }
    }

    #[inline(never)]
    fn ensure_page(index: u8, buf: &mut FlashPage, writer: Option<&RamcodeReady>) -> bool {
        let page = MainFlashPage::from_index(index).unwrap_or_else(|| system::halt());
        fill_expected_page(&mut buf.bytes, index);
        flash::page_bytes(page).iter().eq(&buf.bytes)
            || writer.is_some_and(|ready| apply_checked(ready, page, PageOperation::Program(buf)))
    }

    #[inline(never)]
    fn apply_checked(
        ramcode: &RamcodeReady,
        page: MainFlashPage,
        operation: PageOperation<'_>,
    ) -> bool {
        (0..MAX_PAGE_RETRIES).any(|_| {
            Watchdog::pet();
            #[expect(unsafe_code, reason = "invoke the SRAM writer with IRQs disabled")]
            // SAFETY: only inactive boot pages and the legacy manifest are targets.
            // Program data is staged on the stack and interrupts remain masked.
            unsafe { ramcode::replace_and_verify_main_page(ramcode, page, operation) }.is_ok()
        })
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
        let mut buf = FlashPage::filled(0);

        // Program Stage-1 Slot A (pages 2..16) first, then Stage-0 shim (pages 1, 0).
        // NOTE: While migrating off legacy PVSTG003 (which spans pages 0..20), the board
        // cannot boot from power loss from the first page-2 erase until page 1 finishes
        // (~16 page writes, ~1.5-3 s worst-case at 4 MHz flash clock). Page 0 is unchanged
        // on matching vector tables and is skipped by `ensure_page`.
        let migrated = (0..MAX_MIGRATION_ATTEMPTS).any(|_| {
            let slot_a = SHIM_PAGES_U8..BOOTLOADER_PAGES_U8;
            let shim = (0..SHIM_PAGES_U8).rev();
            // Verify the whole chain before retiring the legacy manifest.
            slot_a
                .chain(shim)
                .all(|index| ensure_page(index, &mut buf, Some(&ramcode)))
                && (0..BOOTLOADER_PAGES_U8).all(|index| ensure_page(index, &mut buf, None))
                && verify_bl_slot(slot_a_flash(), BL_SLOT_A_MAGIC, BL_BASE, BL_SIZE).is_some()
        });

        if !migrated {
            // A failed in-place boot-chain rewrite cannot be rolled back safely. Keep the
            // PVAPP003 manifest intact and stop touching flash; the watchdog will reset
            // the device instead of leaving PA2 latched HIGH while retries run forever.
            system::halt();
        }

        // All 16 pages (0x0800_0000..0x0800_0800) are verified!
        // Erase our own PVAPP003 manifest (page 127) so the new bootloader boots
        // directly into its 90-second recovery window waiting for PVAPP004.
        let _ = apply_checked(
            &ramcode,
            PageIndex::MANIFEST.flash_page(),
            PageOperation::Erase,
        );
        system::sys_reset()
    }
}
