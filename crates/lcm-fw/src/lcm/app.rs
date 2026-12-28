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
        led(count < 10);
        // The M0 has no divider. Wrap explicitly to keep the blink period cheap.
        count = if count == 19 { 0 } else { count + 1 };
        send(link.request(Board::PintV));
        let parked = receive(&mut frame, 25)
            .and_then(|n| frame.get(..n))
            .is_some_and(|bytes| link.receive_parked(bytes).unwrap_or(false));
        if shutdown.sample_parked(pressed(), parked) {
            off()
        }
        delay(51);
    }
}
