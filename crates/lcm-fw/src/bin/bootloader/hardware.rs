//! Select a verified application handoff or park the board.
use super::{frame::RxFrame, install, manifest::VerifiedEntry};
use hk32f030m::{
    MainFlashPage,
    hal::{
        flash::{self, FlashProgramError, MainFlash, RamcodeReady},
        gpio::PortsLocked,
        startup::PolledHardware,
    },
};
use lcm_fw::board::boot::{self, BodyComplete, SlotInstall};
use lcm_protocol::update::{APP_WRITABLE_MASK, BodyPage, SLOT_B_BASE};

use ramcode::PageOperation;

mod ramcode {
    hk32f030m::flash_ramcode!();
}

/// Issued once at startup. Consume it to prepare the RAM writer on demand.
pub(super) struct FlashInit(());

impl FlashInit {
    pub(super) fn prepare(self, flash: &mut MainFlash) -> FlashWriter<'_> {
        #[expect(unsafe_code, reason = "copy the page writer to reserved SRAM once")]
        // SAFETY: prepare_handoff issues one token while IRQs are masked.
        // The Slot A linker script reserves 256 bytes at SRAM_BASE and
        // supplies ram_source in flash with at least 256 readable bytes.
        let ready = unsafe { flash::copy_ramcode() };
        FlashWriter { flash, ready }
    }
}

pub(super) struct FlashWriter<'a> {
    flash: &'a mut MainFlash,
    ready: RamcodeReady,
}

impl FlashWriter<'_> {
    pub(super) fn flash(&self) -> &MainFlash {
        self.flash
    }

    pub(super) fn begin(&mut self) -> Result<SlotInstall<SLOT_B_BASE>, FlashProgramError> {
        SlotInstall::begin(|page| self.apply(page, PageOperation::Erase))
    }

    // Borrow the invalidated slot only for the duration of a body write.
    pub(super) fn write_body_page(
        &mut self,
        _slot: &SlotInstall<SLOT_B_BASE>,
        page: BodyPage,
        frame: &RxFrame,
    ) -> Result<(), FlashProgramError> {
        self.apply(
            page.as_page_index().flash_page(),
            PageOperation::Program(frame.data()),
        )
    }

    pub(super) fn commit(
        &mut self,
        body: BodyComplete<SLOT_B_BASE>,
        manifest: &RxFrame,
    ) -> Result<(), FlashProgramError> {
        body.commit(|page| self.apply(page, PageOperation::Program(manifest.data())))
    }

    #[inline(never)]
    fn apply(
        &mut self,
        page: MainFlashPage,
        operation: PageOperation<'_>,
    ) -> Result<(), FlashProgramError> {
        #[expect(unsafe_code, reason = "call the resident SRAM writer with IRQs masked")]
        // SAFETY: BodyPage and the Slot B commit page both select application
        // flash. Frame data lives in SRAM and interrupts remain masked.
        unsafe {
            ramcode::replace_and_verify_main_page(self.flash, &self.ready, page, operation)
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
pub(super) fn prepare_handoff(mut board: PolledHardware) -> Result<Handoff, PolledHardware> {
    let handoff = install::maintenance(&mut board, FlashInit(())).and_then(|entry| {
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
