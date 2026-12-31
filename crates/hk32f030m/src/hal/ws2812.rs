//! 32 MHz HSI bitbanged WS2812 driver (wire bytes, interrupts masked).

use core::convert::Infallible;
use embedded_hal::digital::OutputPin;
use vesc_leds::LedStrip;

use super::{gpio::Output, mmio::write};
use crate::regs::{GPIO_BRR, GPIO_BSRR, Pin};

#[cfg(target_arch = "arm")]
#[inline]
fn send_bits<const PORT: u32, const PIN: u8>(shifted: u32, bits: u32) {
    const _: () = assert!(GPIO_BRR - GPIO_BSRR == 16);
    let bit: u32 = 1_u32 << PIN;
    let bsrr: u32 = PORT + GPIO_BSRR;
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
fn send_bits<const PORT: u32, const PIN: u8>(mut shifted: u32, mut bits: u32) {
    let bit = 1_u32 << PIN;
    let set_reg = PORT + GPIO_BSRR;
    let reset_reg = PORT + GPIO_BRR;
    while bits != 0 {
        // SAFETY: host test stub; non-ARM targets do not execute MMIO bitbang.
        unsafe {
            if shifted & 0x8000_0000 != 0 {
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
        shifted <<= 1;
        bits -= 1;
    }
}

/// WS2812 output on a push-pull pin at 32 MHz HSI with two flash wait states.
/// Configure the pin before writing. Each nonempty write masks interrupts
/// for the reset and the entire frame.
pub struct Bitbang<const PORT: u32, const PIN: u8>(pub Output<PORT, PIN>);

impl<const PORT: u32, const PIN: u8> LedStrip for Bitbang<PORT, PIN> {
    type Error = Infallible;

    #[inline]
    fn write_bytes(&mut self, mut wire: &[u8]) -> Result<(), Self::Error> {
        if wire.is_empty() {
            return Ok(());
        }
        cortex_m::interrupt::free(|_| {
            // Hold low for the reset interval before the first bit.
            for _ in 0..512 {
                self.0.set_low()?;
            }
            // Keep the 24-bit inner loop for RGB strips. A wire frame can
            // also end in one or two bytes, for example on an RGBW strip.
            while let Some((&[a, b, c], rest)) = wire.split_first_chunk::<3>() {
                send_bits::<PORT, PIN>(u32::from_be_bytes([a, b, c, 0]), 24);
                wire = rest;
            }
            for &byte in wire {
                send_bits::<PORT, PIN>(u32::from(byte) << 24, 8);
            }
            self.0.set_low()
        })
    }
}

/// Fill all 10 RGB pixels with one packed GRB24 color (`(g << 24) | (r << 16) | (b << 8)`)
/// onto non-SWD `(PORT, PIN)` at 32 MHz HSI.
///
/// Requires a [`cortex_m::interrupt::CriticalSection`] witness on bare-metal
/// targets to prove interrupts are masked for the duration of the bitbang.
///
/// # Safety
/// Caller must have configured `(PORT, PIN)` as push-pull output.
#[expect(
    clippy::inline_always,
    reason = "single-use bootloader helper avoids call overhead and keeps flash within budget"
)]
#[inline(always)]
pub unsafe fn fill_10_grb_masked<const PORT: u32, const PIN: u8>(
    grb_hi: u32,
    #[cfg(target_os = "none")] _cs: cortex_m::interrupt::CriticalSection,
) {
    let bit = const { Pin::<PORT, PIN>::new().bit() };
    let brr = PORT + GPIO_BRR;
    // Both counts are nonzero. Testing after the decrement lets Thumb-1
    // branch on its flags without a separate comparison on each iteration.
    let mut i = 512u32;
    loop {
        // SAFETY: holding WS2812 data line low for >80 us reset latch.
        unsafe { write(brr, bit) };
        i -= 1;
        if i == 0 {
            break;
        }
    }
    let mut px = 10u32;
    loop {
        send_bits::<PORT, PIN>(grb_hi, 24);
        px -= 1;
        if px == 0 {
            break;
        }
    }
    // SAFETY: leave WS2812 line low between frames.
    unsafe { write(brr, bit) };
}
