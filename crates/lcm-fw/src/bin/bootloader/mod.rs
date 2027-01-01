//! Stage-1 hardware initialization, recovery indication and handoff.
mod button;
mod frame;
mod hardware;
mod install;
mod manifest;
mod transport;

use hardware::WakePending;
use hk32f030m::hal::startup::ResetEntry;
use lcm_protocol::update::{BL_SLOT_A_MAGIC, BL_VERSION_CURRENT, BOOTLOADER_PAGES_U8};

#[expect(
    clippy::panic,
    reason = "non-zero timing constants are compile-time checked"
)]
const fn nonzero_u32(value: u32) -> core::num::NonZeroU32 {
    match core::num::NonZeroU32::new(value) {
        Some(value) => value,
        None => panic!("timing constants must be nonzero"),
    }
}

hk32f030m::boot_bl_image!(
    magic = BL_SLOT_A_MAGIC,
    bl_version = BL_VERSION_CURRENT,
    app_start_page = BOOTLOADER_PAGES_U8,
    entry = bootloader_main,
);

#[inline(always)]
fn bootloader_main() -> ! {
    #[expect(unsafe_code, reason = "claim the hardware once at the reset entry")]
    // SAFETY: the image entry calls this once per reset, before any other hardware owner.
    let reset = unsafe { ResetEntry::claim() };
    let board = WakePending::start(reset).latch_power();

    match board.prepare_handoff() {
        Ok(handoff) => handoff.boot(),
        Err(shutdown) => shutdown.power_off(),
    }
}
