//! Immutable Stage-0 micro-shim for HK32F030M (pages 0..2, `0x0800_0000..0x0800_0100`).
//!
//! On warm resets (`SFTRSTF | IWDGRSTF`), immediately latches `PA2` HIGH before
//! running FNV-1a so the power rail cannot droop during OTA or watchdog resets
//! (flags are preserved for Stage-1 `lcm-bootloader`; cold boot is untouched).
//! Checks Stage-1 Slot A (`FWBL` at `0x0800_0100`) first; if Slot A is missing
//! or fails FNV-1a, checks fallback Slot B (`FWB2` at `0x0800_0800`). Never
//! erases or programs flash.
#![deny(unsafe_code)]
#![cfg_attr(target_os = "none", no_std, no_main)]

#[cfg(not(target_os = "none"))]
fn main() {}

#[cfg(target_os = "none")]
mod target {
    use hk32f030m::hal::{mmio, system};
    use hk32f030m::memory::FLASH_END;
    use hk32f030m::regs::{AhbClocks, GPIO_BSRR, GPIO_MODER, GPIOA_BASE, RCC_BASE, rcc};
    use lcm_protocol::update::{
        APP_BODY_SIZE_U32, BL_BASE, BL_FNV_LEN, BL_FNV_OFFSET, BL_HEADER_LEN, BL_MIN_LEN,
        BL_SIZE_U32, BL_SLOT_A_MAGIC, BL_SLOT_B_MAGIC, FNV1A_OFFSET_BASIS, FNV1A_PRIME,
        SHIM_MARKER, SLOT_B_BASE,
    };

    const _: () = {
        assert!(BL_FNV_OFFSET.is_multiple_of(4) && BL_FNV_LEN == 4);
        assert!(BL_FNV_OFFSET + BL_FNV_LEN == BL_HEADER_LEN);
        assert!(BL_HEADER_LEN + 2 == BL_MIN_LEN);
        assert!(BL_BASE.is_multiple_of(4) && SLOT_B_BASE.is_multiple_of(4));
        assert!(BL_BASE + BL_SIZE_U32 <= FLASH_END);
        assert!(SLOT_B_BASE + APP_BODY_SIZE_U32 <= FLASH_END);
    };

    #[derive(Clone, Copy)]
    struct Slot {
        base: u32,
        capacity: u32,
        magic: u32,
    }

    const SLOT_A: Slot = Slot {
        base: BL_BASE,
        capacity: BL_SIZE_U32,
        magic: u32::from_le_bytes(*BL_SLOT_A_MAGIC),
    };
    const SLOT_B: Slot = Slot {
        base: SLOT_B_BASE,
        capacity: APP_BODY_SIZE_U32,
        magic: u32::from_le_bytes(*BL_SLOT_B_MAGIC),
    };

    const PA2_BIT: u32 = 1 << 2;
    const PA2_MODER_MASK: u32 = 0b11 << 4;
    const PA2_MODER_OUT: u32 = 1 << 4;

    hk32f030m::boot_shim_image!(marker = SHIM_MARKER, entry = shim_main);

    /// Latch `PA2` HIGH immediately on warm resets (`RCC_CSR` bits 28..31) before
    /// running FNV-1a. Cold POR/PIN resets stay untouched and reset flags are kept
    /// intact for Stage-1 `lcm-bootloader`.
    #[inline(always)]
    fn latch_pa2_on_warm_reset() {
        #[expect(
            unsafe_code,
            clippy::multiple_unsafe_ops_per_block,
            reason = "reset-entry RCC and PA2 latch MMIO sequence"
        )]
        // SAFETY: runs once at reset with no interrupts enabled; RCC and GPIOA
        // register addresses are valid and only `PA2` (`MODER[5:4]`, `BSRR`) is touched.
        unsafe {
            if (mmio::read(RCC_BASE + rcc::CSR) >> 28) != 0 {
                let ahb = RCC_BASE + rcc::AHBENR;
                mmio::write(ahb, mmio::read(ahb) | AhbClocks::GPIOA.bits());
                // Dummy read + DSB guarantee AHB clock-gate propagation before
                // touching GPIOA; otherwise BSRR can miss while MODER drives PA2 LOW.
                let _ = mmio::read(ahb);
                hk32f030m::cortex_m::asm::dsb();
                mmio::write(GPIOA_BASE + GPIO_BSRR, PA2_BIT);
                let moder = GPIOA_BASE + GPIO_MODER;
                // Must clear MODER[5:4] first: HK32F030MF4P6 resets GPIOA_MODER to 0x0000_FFFC
                // (PA1..PA7 = 0b11 analog), so `|=` alone leaves PA2 floating in analog mode.
                mmio::write(moder, (mmio::read(moder) & !PA2_MODER_MASK) | PA2_MODER_OUT);
                mmio::write(GPIOA_BASE + GPIO_BSRR, PA2_BIT);
            }
        }
    }

    /// Jump to a valid slot. Return only when validation fails.
    #[inline(always)]
    fn try_boot(slot: Slot) {
        let base = mmio::addr_to_usize(slot.base);
        let ptr = core::ptr::without_provenance::<u32>(base);
        #[expect(
            unsafe_code,
            clippy::multiple_unsafe_ops_per_block,
            reason = "read aligned 12-byte slot header in main flash"
        )]
        // SAFETY: `slot.base` is aligned and inside main flash for both descriptors.
        let (slot_magic, entry, length_and_version) =
            unsafe { (ptr.read(), ptr.add(1).read(), ptr.add(2).read()) };
        let len = mmio::addr_to_usize(length_and_version & 0xffff);
        // `entry` must be odd (Thumb) so `entry & !1 == entry - 1`, letting us
        // check `base + header_len <= entry - 1 <= base + len - 2` in one unsigned subtract.
        if slot_magic == slot.magic
            && len >= BL_MIN_LEN
            && len <= mmio::addr_to_usize(slot.capacity)
            && (entry & 1) != 0
            && mmio::addr_to_usize(entry).wrapping_sub(base + BL_HEADER_LEN + 1) <= len - BL_MIN_LEN
        {
            let bytes = ptr.cast::<u8>();
            let mut hash = FNV1A_OFFSET_BASIS;
            // Skip the checksum in one step so the hash stays in a register on Thumb-1.
            let mut offset = 0;
            while offset < len {
                if offset == BL_FNV_OFFSET {
                    offset += BL_FNV_LEN;
                }
                #[expect(
                    unsafe_code,
                    clippy::multiple_unsafe_ops_per_block,
                    reason = "read FNV-1a body bytes inside validated slot"
                )]
                // SAFETY: `len <= slot.capacity` lies inside read-only main flash.
                let b = unsafe { bytes.add(offset).read() };
                hash = (hash ^ u32::from(b)).wrapping_mul(FNV1A_PRIME);
                offset += 1;
            }
            #[expect(
                unsafe_code,
                clippy::multiple_unsafe_ops_per_block,
                reason = "read expected FNV-1a word in main flash"
            )]
            // SAFETY: the checksum is 4-byte aligned at offset 12 in the aligned 16-byte header.
            let expected = unsafe { bytes.add(BL_FNV_OFFSET).cast::<u32>().read() };
            if hash == expected {
                #[expect(unsafe_code, reason = "jump to validated Stage-1 Thumb entry")]
                // SAFETY: validated magic, length, odd Thumb `entry_pc`, and FNV-1a;
                // `Reset` has no stack frame so `SP == INITIAL_MSP` and `SPSEL == 0`.
                unsafe {
                    system::branch_entry(entry)
                }
            }
        }
    }

    #[inline(always)]
    fn shim_main() -> ! {
        latch_pa2_on_warm_reset();
        // Validate Slot A (`FWBL`) first, then fallback Slot B (`FWB2`). Running in
        // a single loop inside `Reset` keeps SP untouched at `INITIAL_MSP`
        // (no `push`/`pop`/`bl`/`msr MSP`).
        let mut slot = SLOT_A;
        loop {
            try_boot(slot);
            if slot.base != BL_BASE {
                system::halt()
            }
            slot = SLOT_B;
        }
    }
}
