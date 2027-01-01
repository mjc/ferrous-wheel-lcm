//! Select a verified application handoff or park the board.
use super::{install, manifest::VerifiedEntry};
use hk32f030m::hal::{gpio::PortsLocked, startup::PolledHardware};

use lcm_fw::board::boot;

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
