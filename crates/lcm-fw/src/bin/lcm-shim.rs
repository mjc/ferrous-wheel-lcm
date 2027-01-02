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
        APP_BODY_SIZE_U32, BL_BASE, BL_SIZE_U32, BL_SLOT_A_MAGIC, BL_SLOT_B_MAGIC,
        FNV1A_OFFSET_BASIS, FNV1A_PRIME, SHIM_MARKER, SLOT_B_BASE,
    };

    const _: () = {
        assert!(BL_BASE + BL_SIZE_U32 <= FLASH_END);
        assert!(SLOT_B_BASE + APP_BODY_SIZE_U32 <= FLASH_END);
    };

    const MAGIC_A: u32 = u32::from_le_bytes(*BL_SLOT_A_MAGIC);
    const MAGIC_B: u32 = u32::from_le_bytes(*BL_SLOT_B_MAGIC);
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

    #[inline(always)]
    fn shim_main() -> ! {
        latch_pa2_on_warm_reset();
        // Validate Slot A (`FWBL` at `BL_BASE`) first, then fallback Slot B (`FWB2` at
        // `SLOT_B_BASE = BL_BASE + BL_SIZE`). Running in a single loop inside `Reset`
        // keeps SP untouched at `INITIAL_MSP` (no `push`/`pop`/`bl`/`msr MSP`).
        let mut base = BL_BASE;
        let mut max_len = BL_SIZE_U32;
        let mut magic = MAGIC_A;
        loop {
            // `base` (`0x0800_0100` or `0x0800_0800`) is 128-byte aligned flash outside
            // the shim's own Rust allocations, so exposed-provenance volatile reads are valid.
            let ptr = core::ptr::with_exposed_provenance::<u32>(mmio::addr_to_usize(base));
            #[expect(
                unsafe_code,
                reason = "volatile read of aligned slot magic word outside shim allocations"
            )]
            // SAFETY: `base` is 4-byte aligned inside main flash (`FLASH_END` asserted above)
            // and disjoint from `lcm-shim`.
            let slot_magic = unsafe { ptr.read_volatile() };
            #[expect(
                unsafe_code,
                clippy::multiple_unsafe_ops_per_block,
                reason = "volatile read of aligned slot body length halfword outside shim allocations"
            )]
            // SAFETY: `base + 8` is 2-byte aligned inside main flash (`FLASH_END` asserted above)
            // and disjoint from `lcm-shim`.
            let len = u32::from(unsafe { ptr.cast::<u16>().add(4).read_volatile() });
            #[expect(
                unsafe_code,
                clippy::multiple_unsafe_ops_per_block,
                reason = "volatile read of aligned slot entry word outside shim allocations"
            )]
            // SAFETY: `base + 4` is 4-byte aligned inside main flash (`FLASH_END` asserted above)
            // and disjoint from `lcm-shim`.
            let entry = unsafe { ptr.add(1).read_volatile() };
            // `entry` must be odd (Thumb) so `entry & !1 == entry - 1`, letting us
            // check `base + 16 <= entry - 1 <= base + len - 2` in one unsigned subtract.
            if slot_magic == magic
                && len >= 18
                && len <= max_len
                && (entry & 1) != 0
                && entry.wrapping_sub(base + 17) <= len - 18
            {
                let bytes = ptr.cast::<u8>();
                let mut hash = FNV1A_OFFSET_BASIS;
                let mut i = 0u32;
                while i < len {
                    if i == 12 {
                        i = 16;
                    }
                    #[expect(
                        unsafe_code,
                        clippy::multiple_unsafe_ops_per_block,
                        reason = "volatile read of FNV-1a body bytes inside validated slot"
                    )]
                    // SAFETY: `len <= max_len` lies strictly inside read-only main flash
                    // disjoint from `lcm-shim`.
                    let b = unsafe { bytes.add(mmio::addr_to_usize(i)).read_volatile() };
                    hash = (hash ^ u32::from(b)).wrapping_mul(FNV1A_PRIME);
                    i += 1;
                }
                #[expect(
                    unsafe_code,
                    clippy::multiple_unsafe_ops_per_block,
                    reason = "volatile read of expected FNV-1a word in main flash"
                )]
                // SAFETY: `base + 12` lies inside the aligned 16-byte slot header in main flash
                // disjoint from `lcm-shim`.
                let expected = unsafe { ptr.add(3).read_volatile() };
                if hash == expected {
                    #[expect(unsafe_code, reason = "jump to validated Stage-1 Thumb entry")]
                    // SAFETY: validated magic, length, odd Thumb `entry_pc`, and FNV-1a;
                    // `Reset` has no stack frame so `SP == INITIAL_MSP` and `SPSEL == 0`.
                    unsafe {
                        system::branch_entry(entry)
                    }
                }
            }
            if base != BL_BASE {
                system::halt()
            }
            base = SLOT_B_BASE;
            max_len = APP_BODY_SIZE_U32;
            magic = MAGIC_B;
        }
    }
}
