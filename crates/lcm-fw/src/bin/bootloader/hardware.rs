//! Select a verified application handoff or park the board.
use super::{install, manifest::VerifiedEntry};
use hk32f030m::hal::{gpio::PortsLocked, startup::PolledHardware};

use lcm_fw::board::boot;

mod ramcode {
    hk32f030m::flash_ramcode!();
}

pub(super) struct FlashWriter(hk32f030m::hal::flash::RamcodeReady);

impl FlashWriter {
    /// The caller initializes the writer only once during reset.
    #[expect(unsafe_code, reason = "caller ensures exclusive initialization")]
    pub(super) unsafe fn new(_hardware: &PolledHardware) -> Self {
        #[expect(unsafe_code, reason = "initialize reserved RAM code")]
        // SAFETY: reset keeps interrupts masked and the linker reserves RAM.
        Self(unsafe { hk32f030m::hal::flash::copy_ramcode() })
    }

    #[expect(unsafe_code, reason = "caller ensures page data resides in SRAM")]
    pub(super) unsafe fn program(
        &self,
        page: hk32f030m::MainFlashPage,
        data: &hk32f030m::hal::flash::FlashPage,
    ) -> Result<(), hk32f030m::hal::flash::FlashProgramError> {
        #[expect(unsafe_code, reason = "invoke RAM page writer during reset")]
        // SAFETY: reset has masked interrupts and data is in the SRAM work buffer.
        unsafe {
            ramcode::program_and_verify_main_page(&self.0, page, data.as_halfwords())
        }
    }
}

/// Try the verified app or return the hardware needed to park.
#[inline(always)]
pub(super) fn prepare_handoff(board: PolledHardware) -> Result<Handoff, PolledHardware> {
    let handoff = install::maintenance(&board).and_then(|entry| {
        let ports_locked = board.lock_gpio()?;
        Some(Handoff {
            entry,
            ports_locked,
        })
    });
    handoff.ok_or(board)
}

pub(super) struct Handoff {
    entry: VerifiedEntry,
    ports_locked: PortsLocked,
}

impl Handoff {
    #[inline(always)]
    pub(super) fn boot(self) -> ! {
        boot::arm_watchdog();
        self.entry.boot(self.ports_locked)
    }
}
