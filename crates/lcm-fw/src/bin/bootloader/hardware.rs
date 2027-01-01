//! Select a verified application handoff or park the board.
use super::{frame::RxFrame, install, manifest::VerifiedEntry};
use hk32f030m::{
    MainFlashPage,
    hal::{
        flash::{self, FlashPage, FlashProgramError, RamcodeReady},
        gpio::PortsLocked,
        startup::PolledHardware,
    },
};
use lcm_fw::board::boot::{self, SlotInstall};
use lcm_protocol::update::{APP_WRITABLE_MASK, BodyPage, SLOT_B_BASE};

mod ramcode {
    hk32f030m::flash_ramcode!();
}

/// Issued once at startup. Consume it to prepare the RAM writer on demand.
pub(super) struct FlashInit(());

impl FlashInit {
    pub(super) fn prepare(self) -> FlashWriter {
        #[expect(unsafe_code, reason = "copy the page writer to reserved SRAM once")]
        // SAFETY: prepare_handoff issues one token while IRQs are masked.
        // The Slot A linker script reserves 256 bytes at SRAM_BASE and
        // supplies ram_source in flash with at least 256 readable bytes.
        FlashWriter(unsafe { flash::copy_ramcode() })
    }
}

pub(super) struct FlashWriter(RamcodeReady);

impl FlashWriter {
    pub(super) fn begin(
        &self,
        erased: &RxFrame,
    ) -> Result<SlotInstall<SLOT_B_BASE>, FlashProgramError> {
        SlotInstall::begin(|page| self.program(page, erased.data()))
    }

    pub(super) fn write_body(
        &self,
        slot: &SlotInstall<SLOT_B_BASE>,
        page: BodyPage,
        frame: &RxFrame,
    ) -> Result<(), FlashProgramError> {
        slot.write_body(page.into(), |target| self.program(target, frame.data()))
    }

    pub(super) fn commit(
        &self,
        slot: SlotInstall<SLOT_B_BASE>,
        manifest: &RxFrame,
    ) -> Result<(), FlashProgramError> {
        slot.commit(|page| self.program(page, manifest.data()))
    }

    #[inline(never)]
    fn program(&self, page: MainFlashPage, data: &FlashPage) -> Result<(), FlashProgramError> {
        #[expect(unsafe_code, reason = "call the resident SRAM writer with IRQs masked")]
        // SAFETY: only SlotInstall<SLOT_B_BASE> supplies destinations here.
        // RxFrame is constructed only in the SRAM work buffer. The reset
        // path keeps interrupts masked until after the last write.
        unsafe {
            ramcode::program_and_verify_main_page(&self.0, page, data.as_halfwords())
        }
    }
}

/// Snapshot of protected pages, with the active-low WRPR bits inverted.
pub(super) struct WriteAccess(u32);

impl WriteAccess {
    #[inline(always)]
    pub(super) fn current() -> Self {
        Self(!flash::wrpr())
    }

    #[inline(always)]
    pub(super) fn application_locked(&self) -> bool {
        self.0 & APP_WRITABLE_MASK != 0
    }

    #[inline(always)]
    pub(super) fn any_page_locked(&self) -> bool {
        self.0 != 0
    }
}

/// Try the verified app or return the hardware needed to park.
#[inline(always)]
pub(super) fn prepare_handoff(board: PolledHardware) -> Result<Handoff, PolledHardware> {
    let handoff = install::maintenance(&board, FlashInit(())).and_then(|entry| {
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
