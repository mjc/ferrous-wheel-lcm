//! Minimal application entered from the loader with power latched, peripherals
//! configured and interrupts masked. No flash operations in the running app.
use super::hw::*;
use lcm_core::{Board, Link, MAX_FRAME};
use lcm_fw::power::Shutdown;

// SAFETY: the packaging tool checks this marker immediately after the vectors.
#[used]
#[unsafe(link_section = ".marker")]
static MARKER: [u8; 8] = *b"PVAPP001";

// SAFETY: unique authenticated app entry in the linked slot.
#[unsafe(no_mangle)]
pub extern "C" fn Reset() -> ! {
    let mut link = Link::default();
    let mut frame = [0; MAX_FRAME];
    let mut shutdown = Shutdown::default();
    let mut count = 0;
    loop {
        if cfg!(feature = "fast-blink") {
            led(count < 2);
            count = if count == 3 { 0 } else { count + 1 };
        } else {
            led(count < 10);
            // The M0 has no divider. Wrap explicitly to keep the blink period cheap.
            count = if count == 19 { 0 } else { count + 1 };
        }
        send(link.request(Board::PintV));
        let refloat_parked = receive(&mut frame, 25)
            .and_then(|n| frame.get(..n))
            .is_some_and(|bytes| {
                // Bench-only OTA trigger frame: [0x02, 5, 36, 0xf5, b'P', b'V', 0xfe, crc_hi, crc_lo, 0x03].
                #[cfg(feature = "bench-ota")]
                if bytes == [2, 5, 36, 0xf5, b'P', b'V', 0xfe, 0x56, 0xbc, 3] {
                    // Cortex-M0 SCB->AIRCR: VECTKEY=0x05FA, SYSRESETREQ=1<<2.
                    write(0xe000_ed0c, 0x05fa_0004);
                    loop {
                        core::hint::spin_loop()
                    }
                }
                link.receive_parked(bytes).unwrap_or(false)
            });
        // On bench-ota builds without Refloat running, allow the power button hold to drop PA2.
        let parked = cfg!(feature = "bench-ota") || refloat_parked;
        if shutdown.sample_parked(pressed(), parked) {
            off()
        }
        delay(51);
    }
}
