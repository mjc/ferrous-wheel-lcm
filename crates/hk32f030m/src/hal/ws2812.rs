//! 32 MHz HSI bitbanged WS2812 driver (GRB wire order, interrupts masked).

use super::mmio::write;
use crate::regs::{GPIO_BRR, GPIO_BSRR, Pin};

#[cfg(target_arch = "arm")]
#[inline(never)]
fn send_byte<const PORT: u32, const PIN: u8>(byte: u8) {
    const _: () = assert!(GPIO_BRR - GPIO_BSRR == 16);
    let bit: u32 = 1_u32 << PIN;
    let bsrr: u32 = PORT + GPIO_BSRR;
    let shifted: u32 = u32::from(byte) << 24;
    let bits: u32 = 8;
    // SAFETY: `bsrr` is `PORT + GPIO_BSRR` (`brr = bsrr + 16`) for the
    // caller-validated non-SWD pin. Using inline Thumb-1 assembly prevents LLVM
    // from hoisting common `BSRR` stores above the bit branch (which previously
    // executed `sxtb`/`cmp`/`bpl` + 2-WS flash refill while the pin was HIGH,
    // stretching `T0H` past ~560 ns and turning every `0` bit into a `1` bit).
    // Matches Floatwheel `io_ws2812.c`: 8 `BSRR` writes (~750 ns) for `1`,
    // 3 `BSRR` writes (~250 ns) for `0`, immediately followed by `BRR`.
    unsafe {
        core::arch::asm!(
            "1:",
            "lsls {shifted}, {shifted}, #1",
            "bcc 2f",
            "str {bit}, [{bsrr}]",
            "str {bit}, [{bsrr}]",
            "str {bit}, [{bsrr}]",
            "str {bit}, [{bsrr}]",
            "str {bit}, [{bsrr}]",
            "str {bit}, [{bsrr}]",
            "str {bit}, [{bsrr}]",
            "str {bit}, [{bsrr}]",
            "str {bit}, [{bsrr}, #16]",
            "b 3f",
            "2:",
            "str {bit}, [{bsrr}]",
            "str {bit}, [{bsrr}]",
            "str {bit}, [{bsrr}]",
            "str {bit}, [{bsrr}, #16]",
            "str {bit}, [{bsrr}, #16]",
            "str {bit}, [{bsrr}, #16]",
            "str {bit}, [{bsrr}, #16]",
            "3:",
            "subs {bits}, #1",
            "bne 1b",
            shifted = inout(reg) shifted => _,
            bits = inout(reg) bits => _,
            bit = in(reg) bit,
            bsrr = in(reg) bsrr,
            options(nostack),
        );
    }
}

#[cfg(not(target_arch = "arm"))]
#[inline(never)]
fn send_byte<const PORT: u32, const PIN: u8>(mut byte: u8) {
    let bit = 1_u32 << PIN;
    let set_reg = PORT + GPIO_BSRR;
    let reset_reg = PORT + GPIO_BRR;
    let mut bits = 8_u8;
    while bits != 0 {
        // SAFETY: host test stub; non-ARM targets do not execute MMIO bitbang.
        unsafe {
            if byte & 0x80 != 0 {
                for _ in 0..8 {
                    write(set_reg, bit);
                }
            } else {
                for _ in 0..3 {
                    write(set_reg, bit);
                }
            }
            write(reset_reg, bit);
        }
        byte <<= 1;
        bits -= 1;
    }
}

/// Bitbang 10 RGB pixels (in GRB wire order) onto non-SWD `(PORT, PIN)` at 32 MHz HSI.
///
/// Caller must have configured the pin as push-pull output; interrupts are masked
/// for the duration of the frame.
#[inline(never)]
pub fn bitbang_10_grb<const PORT: u32, const PIN: u8>(pixels: &[[u8; 3]; 10]) {
    let bit = const { Pin::<PORT, PIN>::new().bit() };
    let brr = PORT + GPIO_BRR;
    let transmit = || {
        // Reset pulse (>80 us low) before latching a new frame.
        for _ in 0..512 {
            // SAFETY: holding WS2812 data line low for reset latch.
            unsafe { write(brr, bit) };
        }
        for &[r, g, b] in pixels {
            send_byte::<PORT, PIN>(g);
            send_byte::<PORT, PIN>(r);
            send_byte::<PORT, PIN>(b);
        }
        // SAFETY: leave WS2812 line low between frames.
        unsafe { write(brr, bit) };
    };
    #[cfg(target_arch = "arm")]
    cortex_m::interrupt::free(|_| transmit());
    #[cfg(not(target_arch = "arm"))]
    transmit();
}
