//! One-shot migrator that installs the compact Stage 0 image over legacy Slot A.
#![cfg_attr(target_os = "none", no_std, no_main)]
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

#[cfg(not(target_os = "none"))]
fn main() {}

#[cfg(target_os = "none")]
mod target {
    use hk32f030m::hal::{flash, iwdg::Watchdog, system};
    use hk32f030m::{FLASH_BASE, INITIAL_MSP, MainFlashPage, PAGE_SIZE};
    use lcm_fw::recovery::APP_MARKER;
    use lcm_protocol::stage0::{
        APP_BASE, STAGE0_MARKER, STAGE0_PAGES_U8, STAGE0_SIZE, STAGE0_WRPR_MASK,
    };

    // Rust's include_bytes! requires a literal path after macro expansion and
    // option_env! cannot select between file contents and an array. Set
    // RUSTFLAGS='--cfg stage0_migrate_image' and LCM_STAGE0_MIGRATE_BIN to embed
    // a real image; the default build contains an invalid erased-image sentinel
    // and safely powers off until a real Stage 0 payload is supplied.
    #[cfg(stage0_migrate_image)]
    const STAGE0_IMAGE: &[u8; STAGE0_SIZE] = include_bytes!(env!("LCM_STAGE0_MIGRATE_BIN"));
    #[cfg(not(stage0_migrate_image))]
    const STAGE0_IMAGE: &[u8; STAGE0_SIZE] = &[0xff; STAGE0_SIZE];

    const STAGE0_BASE: u32 = FLASH_BASE;
    const STAGE0_END: u32 = APP_BASE;
    const RESET_MIN: u32 = STAGE0_BASE + 0x00c0;

    hk32f030m::boot_image!(marker = APP_MARKER, entry = migrate_main);
    hk32f030m::flash_ramcode!();

    fn fail_closed() -> ! {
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
        let non_erased = STAGE0_IMAGE.iter().any(|byte| *byte != 0xff);
        (msp == INITIAL_MSP
            && reset & 1 != 0
            && (reset & !1) >= RESET_MIN
            && (reset & !1) < STAGE0_END
            && marker_ok
            && non_erased)
            .then_some(crc)
    }

    fn migrate_main() -> ! {
        system::disable_interrupts();
        // SAFETY: reset entry and linker script reserve the RAM execution region.
        let ramcode = unsafe { flash::copy_ramcode() };
        let expected_crc = match valid_image() {
            Some(crc) => crc,
            None => fail_closed(),
        };
        // FLASH_WRPR is active-low, one bit per four 128-byte pages.
        // Stage 0 pages must all be writable; Option Bytes are never touched.
        if flash::wrpr() & STAGE0_WRPR_MASK != STAGE0_WRPR_MASK {
            fail_closed();
        }

        for (page_index, bytes) in STAGE0_IMAGE
            .as_chunks::<PAGE_SIZE>()
            .0
            .iter()
            .enumerate()
            .take(usize::from(STAGE0_PAGES_U8))
        {
            let Ok(page_index) = u8::try_from(page_index) else {
                fail_closed();
            };
            let Some(page) = MainFlashPage::from_index(page_index) else {
                fail_closed();
            };
            let mut data = [0u8; PAGE_SIZE];
            data.copy_from_slice(bytes);
            // SAFETY: page indexes 0..STAGE0_PAGES_U8 are exactly Stage 0's protected region;
            // data is copied to SRAM and `.ramcode` was relocated before erase.
            if !unsafe { program_and_verify_main_page(&ramcode, page, &data) } {
                fail_closed();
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
                fail_closed();
            }
            crc = vesc_protocol::crc16_update(crc, &[actual]);
        }
        if crc != expected_crc {
            fail_closed();
        }
        system::sys_reset()
    }
}
