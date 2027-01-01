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
        clock,
        flash::{self, FlashPage, FlashProgramResult, RamcodeReady},
        iwdg::{IwdgPrescaler, IwdgReload, Watchdog},
        mmio, system,
    };
    use hk32f030m::regs::{
        AhbClocks, GPIO_BSRR, GPIO_MODER, GPIOA_BASE, Pin, PinMode, RCC_BASE, rcc,
    };
    use hk32f030m::{MainFlashPage, PAGE_SIZE};
    use lcm_protocol::update::{
        BL_BASE, BL_PAGES_U8, BL_SIZE, BL_SLOT_A_MAGIC, BL_SLOT_B_MAGIC, BL_VERSION_CURRENT,
        BOOTLOADER_PAGES_U8, BOOTLOADER_WRPR_MASK, PageIndex, SHIM_PAGES_U8, verify_bl_slot,
    };

    const IWDG_RELOAD_3S: IwdgReload = IwdgReload::new(1335);

    mod ramcode {
        hk32f030m::flash_ramcode!();
    }

    const CLOCK_WAIT_LIMIT: u32 = 100_000;
    const MAX_RETRIES: u8 = 3;
    const PA2_BIT: u32 = Pin::<GPIOA_BASE, 2>::new().bit();
    const PA2_MODER_MASK: u32 = 0b11 << (2 * 2);
    const PA2_MODER_OUT: u32 = (PinMode::Output as u32) << (2 * 2);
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

    #[inline(always)]
    fn expected_page(page_idx: u8) -> &'static [u8; PAGE_SIZE] {
        &NEW_BL_PADDED.as_chunks::<PAGE_SIZE>().0[usize::from(page_idx)]
    }

    #[inline(never)]
    #[expect(
        clippy::manual_memcpy,
        reason = "copy_from_slice links a 40-byte larger Thumb image"
    )]
    fn fill_page(dst: &mut [u8; PAGE_SIZE], idx: u8) {
        let expected = expected_page(idx);
        for i in 0..PAGE_SIZE {
            dst[i] = expected[i];
        }
    }

    #[inline(never)]
    fn page_matches(flash_page: MainFlashPage, page_idx: u8) -> bool {
        let current = flash::page_bytes(flash_page);
        let expected = expected_page(page_idx);
        for i in 0..PAGE_SIZE {
            if current[i] != expected[i] {
                return false;
            }
        }
        true
    }

    #[inline(never)]
    fn write_page(ramcode: &RamcodeReady, page: MainFlashPage, data: &FlashPage) -> bool {
        Watchdog::pet();
        #[expect(unsafe_code, reason = "invoke .ramcode page writer with IRQs disabled")]
        // SAFETY: `page` is validated outside `lcm-shim` (pages 2..16, 16, or 127),
        // `data` is 4-byte aligned in SRAM, and interrupts remain masked.
        unsafe {
            ramcode::program_and_verify_main_page(ramcode, page, data.as_halfwords())
                == FlashProgramResult::Ok
        }
    }

    #[inline(never)]
    fn init_clocks_and_latch() {
        #[expect(
            unsafe_code,
            clippy::multiple_unsafe_ops_per_block,
            reason = "reset-entry clock, PA2 latch, and IWDG init sequence"
        )]
        // SAFETY: runs at entry with interrupts disabled; leaves Option Bytes and SWD untouched.
        unsafe {
            clock::init_hsi_32mhz(CLOCK_WAIT_LIMIT);
            // Match bootloader flash interface timing (32 MHz / 8 = 4 MHz) and HCLK/PCLK = /1.
            let fdiv = RCC_BASE + rcc::FLASH_CLK_DIV;
            mmio::write(
                fdiv,
                (mmio::read(fdiv) & !rcc::FLASH_CLK_DIV_MASK) | rcc::FLASH_CLK_DIV_8,
            );
            let cfgr = RCC_BASE + rcc::CFGR;
            let cfgr_clear = rcc::CFGR_HSI_PRESCALER_MASK | (rcc::CFGR_HSI_PRESCALER_MASK << 8);
            mmio::write(cfgr, mmio::read(cfgr) & !cfgr_clear);
            let mut wait = CLOCK_WAIT_LIMIT;
            while mmio::read(cfgr) & rcc::CFGR_SWS_MASK != rcc::CFGR_SWS_HSI {
                if wait == 0 {
                    system::sys_reset();
                }
                wait -= 1;
            }
            // Latch PA2 high immediately so power stays on during flash replacement.
            let ahb = RCC_BASE + rcc::AHBENR;
            mmio::write(ahb, mmio::read(ahb) | AhbClocks::GPIOA.bits());
            let _ = mmio::read(ahb);
            hk32f030m::cortex_m::asm::dsb();
            mmio::write(GPIOA_BASE + GPIO_BSRR, PA2_BIT);
            // HK32F030MF4P6 resets GPIOA_MODER to 0x0000_FFFC (PA1..PA7 = 0b11 analog),
            // so always clear PA2 MODER[5:4] before setting 0b01 output mode.
            let moder = mmio::read(GPIOA_BASE + GPIO_MODER);
            if (moder & PA2_MODER_MASK) != PA2_MODER_OUT {
                mmio::write(
                    GPIOA_BASE + GPIO_MODER,
                    (moder & !PA2_MODER_MASK) | PA2_MODER_OUT,
                );
                mmio::write(GPIOA_BASE + GPIO_BSRR, PA2_BIT);
            }
            // Arm software IWDG (~3 s) on every updater boot (including warm resets
            // where `lcm-shim` already set PA2 to output) so halt() cannot wedge PA2 ON.
            Watchdog::start(IwdgPrescaler::Div256, IWDG_RELOAD_3S);
        }
    }

    fn updater_main() -> ! {
        system::disable_interrupts();
        init_clocks_and_latch();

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
            system::halt();
        }

        #[expect(unsafe_code, reason = "copy .ramcode once into reserved SRAM")]
        // SAFETY: linker reserves disjoint ROM/SRAM ramcode regions.
        let ramcode = unsafe { flash::copy_ramcode() };
        let mut buf_slot = core::mem::MaybeUninit::<FlashPage>::uninit();
        let Some(header_page) = MainFlashPage::from_index(SHIM_PAGES_U8) else {
            system::halt();
        };

        let mut all_match = true;
        let mut check_idx = 0u8;
        while check_idx < BL_PAGES_U8 {
            let Some(page) = MainFlashPage::from_index(SHIM_PAGES_U8 + check_idx) else {
                system::halt();
            };
            if !page_matches(page, check_idx) {
                all_match = false;
                break;
            }
            check_idx += 1;
        }

        // Older bootloaders can launch this updater despite protected Slot A.
        // If a rewrite is needed, retire only our own app manifest when Slot A
        // is valid; the shim then boots Slot A and enters app recovery. Keep
        // Slot B intact when Slot A is invalid, since it may be the only image.
        if !all_match && flash::wrpr() & BOOTLOADER_WRPR_MASK != BOOTLOADER_WRPR_MASK {
            if verify_bl_slot(slot_a_flash(), BL_SLOT_A_MAGIC, BL_BASE, BL_SIZE).is_none() {
                system::halt();
            }
            let buf = fill_erased(&mut buf_slot);
            let _ = write_page(&ramcode, PageIndex::MANIFEST.flash_page(), buf);
            system::sys_reset()
        }

        if !all_match {
            let mut verified = false;
            let mut attempt = 0u8;
            while attempt < MAX_RETRIES {
                attempt += 1;
                // Step 1: Invalidate Slot A header (page 2) FIRST so any power cut
                // forces `lcm-shim` to fall back to Slot B (`FWB2`).
                let buf = fill_erased(&mut buf_slot);
                if !write_page(&ramcode, header_page, buf) {
                    continue;
                }
                // Step 2: Program pages 3..16, skipping unchanged pages.
                let mut ok = true;
                let mut idx = 1u8;
                while idx < BL_PAGES_U8 {
                    let Some(page) = MainFlashPage::from_index(SHIM_PAGES_U8 + idx) else {
                        system::halt();
                    };
                    if !page_matches(page, idx) {
                        fill_page(&mut buf.bytes, idx);
                        if !write_page(&ramcode, page, buf) {
                            ok = false;
                            break;
                        }
                    }
                    idx += 1;
                }
                if !ok {
                    continue;
                }
                // Step 3: Commit Slot A header (page 2) LAST.
                fill_page(&mut buf.bytes, 0);
                if !write_page(&ramcode, header_page, buf) {
                    continue;
                }
                // Step 4: Verify full Slot A FNV-1a before touching Slot B or manifest.
                if verify_bl_slot(slot_a_flash(), BL_SLOT_A_MAGIC, BL_BASE, BL_SIZE).is_some() {
                    verified = true;
                    break;
                }
            }
            if !verified {
                // Keep Slot B intact so the next reset retries cleanly.
                system::halt();
            }
        }

        // Cleanup: erase app manifest (page 127) first, then Slot B header (page 16).
        // Slot A is already valid and always wins over Slot B in `lcm-shim`.
        let buf = fill_erased(&mut buf_slot);
        let _ = write_page(&ramcode, PageIndex::MANIFEST.flash_page(), buf);
        let _ = write_page(&ramcode, PageIndex::FIRST.flash_page(), buf);
        system::sys_reset()
    }
}
