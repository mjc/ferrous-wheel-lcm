//! Stage-1 hardware initialization, recovery indication and handoff.
mod frame;
mod hardware;
mod install;
mod manifest;
mod transport;

use hk32f030m::hal::startup::ResetEntry;
use lcm_fw::board::boot;
use lcm_protocol::update::{BL_VERSION_CURRENT, BOOTLOADER_PAGES_U8, ResidentBootloader};

hk32f030m::boot_bl_image!(
    magic = ResidentBootloader::MAGIC,
    bl_version = BL_VERSION_CURRENT,
    app_start_page = BOOTLOADER_PAGES_U8,
    entry = bootloader_main,
);

#[inline(always)]
fn bootloader_main(reset: ResetEntry) -> ! {
    let board = boot::start(reset);

    match hardware::prepare_handoff(board) {
        Ok(handoff) => handoff.boot(),
        Err(board) => boot::park(board),
    }
}
