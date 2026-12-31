//! Immutable Stage-0 micro-shim for HK32F030M (pages 0..2, `0x0800_0000..0x0800_0100`).
//!
//! On warm resets (`SFTRSTF | IWDGRSTF`), immediately latches `PA2` HIGH before
//! running FNV-1a so the power rail cannot droop during OTA or watchdog resets
//! (flags are preserved for Stage-1 `lcm-bootloader`; cold boot is untouched).
//! Checks Stage-1 Slot A (`FWBL` at `0x0800_0100`) first; if Slot A is missing
//! or fails FNV-1a, checks fallback Slot B (`FWB2` at `0x0800_0800`). Never
//! erases or programs flash.
#![cfg_attr(target_os = "none", no_std, no_main)]

#[cfg(not(target_os = "none"))]
fn main() {}

#[cfg(target_os = "none")]
mod target {
    use hk32f030m::hal::mmio;
    use hk32f030m::regs::{AhbClocks, GPIO_BSRR, GPIO_MODER, GPIOA_BASE, RCC_BASE, rcc};
    use lcm_protocol::update::{
        APP_BODY_SIZE_U32, BL_BASE, BL_SIZE_U32, BL_SLOT_A_MAGIC, BL_SLOT_B_MAGIC,
        FNV1A_OFFSET_BASIS, FNV1A_PRIME, SHIM_MARKER, SLOT_B_BASE,
    };

    const MAGIC_A: u32 = u32::from_le_bytes(*BL_SLOT_A_MAGIC);
    const MAGIC_B: u32 = u32::from_le_bytes(*BL_SLOT_B_MAGIC);
    const PA2_BIT: u32 = 1 << 2;
    const PA2_MODER_MASK: u32 = 0b11 << 4;
    const PA2_MODER_OUT: u32 = 1 << 4;

    hk32f030m::boot_shim_image!(marker = SHIM_MARKER, entry = shim_main);

    #[inline(always)]
    fn shim_main() -> ! {
        // Latch PA2 HIGH immediately on warm resets (SFTRSTF/IWDGRSTF/WWDGRSTF/LPWRRSTF,
        // RCC_CSR bits 28..31; cold POR/PIN resets stay untouched). Do NOT clear RCC_CSR
        // flags — Stage-1 `lcm-bootloader` inspects them. On HK32F030MF4P6 silicon,
        // GPIOA_MODER resets to `0x0000_FFFC` (PA1..PA7 in `0b11` analog mode, not `0b00`),
        // so we MUST clear PA2 MODER[5:4] before setting `0b01` output mode (leaving SWD untouched).
        // SAFETY: RCC and GPIOA register addresses are valid at reset entry.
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
        // Validate Slot A (`FWBL` at `BL_BASE`) first, then fallback Slot B (`FWB2` at
        // `SLOT_B_BASE = BL_BASE + BL_SIZE`). Running in a single loop inside `Reset`
        // keeps SP untouched at `INITIAL_MSP` (no `push`/`pop`/`bl`/`msr MSP`).
        let mut base = BL_BASE;
        let mut max_len = BL_SIZE_U32;
        let mut magic = MAGIC_A;
        loop {
            // SAFETY: `base` (`0x0800_0100` or `0x0800_0800`) is 128-byte aligned flash,
            // so the first four `u32` words are aligned and always readable.
            let ptr = core::ptr::without_provenance::<u32>(mmio::addr_to_usize(base));
            let (slot_magic, entry, w2) =
                unsafe { (ptr.read(), ptr.add(1).read(), ptr.add(2).read()) };
            let len = w2 & 0xffff;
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
                    // SAFETY: `len <= max_len` lies strictly inside read-only main flash.
                    let b = unsafe { bytes.add(mmio::addr_to_usize(i)).read() };
                    hash = (hash ^ u32::from(b)).wrapping_mul(FNV1A_PRIME);
                    i += 1;
                }
                // Read expected FNV-1a after the loop so LLVM keeps `Reset` stackless (`SP == INITIAL_MSP`).
                if hash == unsafe { ptr.add(3).read() } {
                    // SAFETY: validated magic, length, odd Thumb `entry_pc`, and FNV-1a;
                    // `Reset` has no stack frame so `SP == INITIAL_MSP` and `SPSEL == 0`.
                    unsafe {
                        core::arch::asm!(
                            "bx {pc}",
                            pc = in(reg) entry,
                            options(noreturn),
                        )
                    }
                }
            }
            if base != BL_BASE {
                // SAFETY: `Halt` is the endless exception loop emitted by `boot_image!`.
                unsafe { core::arch::asm!("b Halt", options(noreturn)) }
            }
            base = SLOT_B_BASE;
            max_len = APP_BODY_SIZE_U32;
            magic = MAGIC_B;
        }
    }
}
