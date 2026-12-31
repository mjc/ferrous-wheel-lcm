//! Self-contained Slot B bootloader updater (`FWB2` at `0x0800_0A00`).
//!
//! Invoked either by Stage-1 Slot A (`lcm-bootloader`) via the `PVAPP004`
//! manifest or directly by Stage-0 (`lcm-shim`) after a power cut mid-update.
//! Replaces Slot A pages `4..20` (`0x0800_0200..0x0800_0A00`) with the embedded
//! `FWBL` image, keeping page 4 invalidated until all other pages verify so
//! `lcm-shim` always falls back to Slot B across any power interruption.
#![cfg_attr(target_os = "none", no_std, no_main)]

#[cfg(not(all(target_os = "none", feature = "bl-updater")))]
fn main() {}

#[cfg(all(target_os = "none", feature = "bl-updater"))]
mod target {
    use hk32f030m::hal::{
        flash::{self, FlashProgramResult, RamcodeReady},
        iwdg::{IwdgPrescaler, IwdgReload, Watchdog},
        mmio, system,
    };
    use hk32f030m::memory::HSI_TRIM_ADDR;
    use hk32f030m::regs::{
        AhbClocks, FLASH_CTRL_BASE, GPIO_BSRR, GPIO_MODER, GPIOA_BASE, IWDG_BASE, IWDG_KEY_RELOAD,
        IWDG_KEY_START, IWDG_KEY_UNLOCK, IWDG_KR, IWDG_SR_ADDR, Pin, PinMode, RCC_BASE,
        flash as flash_regs, iwdg, rcc,
    };
    const IWDG_RELOAD_3S: IwdgReload = IwdgReload::new(1335);
    use hk32f030m::{MainFlashPage, PAGE_SIZE};
    use lcm_protocol::update::{
        BL_BASE, BL_PAGES_U8, BL_SIZE, BL_SLOT_A_MAGIC, BL_SLOT_B_MAGIC, BL_VERSION_CURRENT,
        BOOTLOADER_PAGES_U8, PageIndex, SHIM_PAGES_U8, verify_bl_slot,
    };

    mod ramcode {
        hk32f030m::flash_ramcode!();
    }

    const CLOCK_WAIT_LIMIT: u32 = 100_000;
    const MAX_RETRIES: u8 = 3;
    const PA2_BIT: u32 = Pin::<GPIOA_BASE, 2>::new().bit();
    const PA2_MODER_MASK: u32 = 0b11 << (2 * 2);
    const PA2_MODER_OUT: u32 = (PinMode::Output as u32) << (2 * 2);
    const NEW_BL: &[u8] = include_bytes!(env!("LCM_BL_IMAGE_PATH"));

    hk32f030m::boot_bl_image!(
        magic = BL_SLOT_B_MAGIC,
        bl_version = BL_VERSION_CURRENT,
        app_start_page = BOOTLOADER_PAGES_U8,
        entry = updater_main,
    );

    #[inline(never)]
    fn slot_a_flash() -> &'static [u8; BL_SIZE] {
        // SAFETY: `BL_BASE..BL_BASE + BL_SIZE` is contiguous main flash (`0x0800_0200..0x0800_0A00`).
        unsafe { &*core::ptr::without_provenance::<[u8; BL_SIZE]>(mmio::addr_to_usize(BL_BASE)) }
    }

    #[inline(never)]
    fn fill_page(dst: &mut [u8; PAGE_SIZE], page_idx: u8) {
        let start = usize::from(page_idx) * PAGE_SIZE;
        let mut i = 0usize;
        while i < PAGE_SIZE {
            dst[i] = NEW_BL.get(start + i).copied().unwrap_or(0xff);
            i += 1;
        }
    }

    #[inline(never)]
    fn page_matches(flash_page: MainFlashPage, expected: &[u8; PAGE_SIZE]) -> bool {
        // SAFETY: `flash_page` is a validated 128-byte-aligned main flash page.
        let current = unsafe {
            &*core::ptr::without_provenance::<[u8; PAGE_SIZE]>(mmio::addr_to_usize(
                flash_page.address(),
            ))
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
    fn write_page(ramcode: &RamcodeReady, page: MainFlashPage, data: &AlignedBuf) -> bool {
        Watchdog::pet();
        // SAFETY: `page` is validated outside `lcm-shim` (pages 4..20, 20, or 127),
        // `data` is 2-byte aligned in SRAM, and interrupts remain masked.
        unsafe {
            let halfwords = &*data.0.as_ptr().cast::<[u16; PAGE_SIZE / 2]>();
            ramcode::program_and_verify_main_page(ramcode, page, halfwords)
                == FlashProgramResult::Ok
        }
    }

    #[inline(never)]
    fn init_clocks_and_latch() {
        // SAFETY: runs at entry with interrupts disabled; leaves Option Bytes and SWD untouched.
        unsafe {
            let flash_acr = FLASH_CTRL_BASE + flash_regs::ACR;
            mmio::write(
                flash_acr,
                (mmio::read(flash_acr) & !flash_regs::FLASH_ACR_LATENCY_MASK)
                    | flash_regs::FLASH_ACR_LATENCY_2WS,
            );
            let trim = mmio::read(HSI_TRIM_ADDR);
            let mut cr = mmio::read(RCC_BASE + rcc::CR) | rcc::CR_HSION;
            let trimmed = (trim << rcc::CR_HSITRIM_SHIFT) & rcc::CR_HSITRIM_MASK;
            if trimmed != 0 && (trim & (trim >> 16)) == 0 {
                cr = (cr & !rcc::CR_HSITRIM_MASK) | trimmed;
            }
            mmio::write(RCC_BASE + rcc::CR, cr);
            let mut wait = CLOCK_WAIT_LIMIT;
            while mmio::read(RCC_BASE + rcc::CR) & rcc::CR_HSIRDY == 0 {
                if wait == 0 {
                    system::sys_reset();
                }
                wait -= 1;
            }
            // Match bootloader flash interface timing (32 MHz / 8 = 4 MHz) and HCLK/PCLK = /1.
            let fdiv = RCC_BASE + rcc::FLASH_CLK_DIV;
            mmio::write(
                fdiv,
                (mmio::read(fdiv) & !rcc::FLASH_CLK_DIV_MASK) | rcc::FLASH_CLK_DIV_8,
            );
            let cfgr = RCC_BASE + rcc::CFGR;
            let cfgr_clear = (rcc::CFGR_HSI_PRESCALER_MASK as u32)
                | ((rcc::CFGR_HSI_PRESCALER_MASK as u32) << 8);
            mmio::write(cfgr, mmio::read(cfgr) & !cfgr_clear);
            wait = CLOCK_WAIT_LIMIT;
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
            mmio::write(IWDG_KR, IWDG_KEY_START);
            mmio::write(IWDG_KR, IWDG_KEY_UNLOCK);
            mmio::write(IWDG_BASE + iwdg::PR, IwdgPrescaler::Div256.raw());
            mmio::write(IWDG_BASE + iwdg::RLR, IWDG_RELOAD_3S.raw());
            while mmio::read(IWDG_SR_ADDR) & (iwdg::SR_PVU | iwdg::SR_RVU) != 0 {}
            mmio::write(IWDG_KR, IWDG_KEY_RELOAD);
        }
    }

    fn updater_main() -> ! {
        system::disable_interrupts();
        init_clocks_and_latch();

        // Never run if the embedded Slot A image itself fails validation.
        if NEW_BL.len() > BL_SIZE
            || verify_bl_slot(NEW_BL, BL_SLOT_A_MAGIC, BL_BASE, BL_SIZE).is_none()
        {
            system::halt();
        }

        // SAFETY: linker reserves disjoint ROM/SRAM ramcode regions.
        let ramcode = unsafe { flash::copy_ramcode() };
        let mut buf = AlignedBuf([0xffu8; PAGE_SIZE]);
        let erased = AlignedBuf([0xffu8; PAGE_SIZE]);
        let Some(header_page) = MainFlashPage::from_index(SHIM_PAGES_U8) else {
            system::halt();
        };

        let mut all_match = true;
        let mut check_idx = 0u8;
        while check_idx < BL_PAGES_U8 {
            fill_page(&mut buf.0, check_idx);
            let Some(page) = MainFlashPage::from_index(SHIM_PAGES_U8 + check_idx) else {
                system::halt();
            };
            if !page_matches(page, &buf.0) {
                all_match = false;
                break;
            }
            check_idx += 1;
        }

        if !all_match {
            let mut verified = false;
            let mut attempt = 0u8;
            while attempt < MAX_RETRIES {
                attempt += 1;
                // Step 1: Invalidate Slot A header (page 4) FIRST so any power cut
                // forces `lcm-shim` to fall back to Slot B (`FWB2`).
                if !write_page(&ramcode, header_page, &erased) {
                    continue;
                }
                // Step 2: Program pages 5..20, skipping unchanged pages.
                let mut ok = true;
                let mut idx = 1u8;
                while idx < BL_PAGES_U8 {
                    fill_page(&mut buf.0, idx);
                    let Some(page) = MainFlashPage::from_index(SHIM_PAGES_U8 + idx) else {
                        system::halt();
                    };
                    if !page_matches(page, &buf.0) && !write_page(&ramcode, page, &buf) {
                        ok = false;
                        break;
                    }
                    idx += 1;
                }
                if !ok {
                    continue;
                }
                // Step 3: Commit Slot A header (page 4) LAST.
                fill_page(&mut buf.0, 0);
                if !write_page(&ramcode, header_page, &buf) {
                    continue;
                }
                // Step 4: Verify full Slot A CRC-16 before touching Slot B or manifest.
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

        // Cleanup: erase app manifest (page 127) first, then Slot B header (page 20).
        // Slot A is already valid and always wins over Slot B in `lcm-shim`.
        let _ = write_page(&ramcode, PageIndex::MANIFEST.flash_page(), &erased);
        let _ = write_page(&ramcode, PageIndex::FIRST.flash_page(), &erased);
        system::sys_reset()
    }
}
