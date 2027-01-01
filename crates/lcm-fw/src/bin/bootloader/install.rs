//! Select a boot entry or install an update, committing the manifest last.
use super::{
    button,
    frame::{WorkBuf, init_work_ff},
    hardware::recovery_led,
    manifest,
    transport::{Request, exchange},
};
use hk32f030m::hal::{
    flash::{self, FlashPage, FlashProgramResult, RamcodeReady},
    startup::PolledHardware,
};
use lcm_protocol::update::{BOOTLOADER_WRPR_MASK, BodyPage, PageIndex};

const MAINTENANCE_POLLS: u32 = 600;
const RECOVERY_POLLS: u32 = 20;
const CONFIRM_COUNT: u32 = 3;

mod ramcode {
    hk32f030m::flash_ramcode!();
}

#[inline(never)]
fn program_page(ramcode: &RamcodeReady, page: PageIndex, data: &FlashPage) -> Option<()> {
    #[expect(unsafe_code, reason = "invoke .ramcode page writer with IRQs disabled")]
    // SAFETY: `PageIndex` maps only to application pages; RAMcode is resident
    // and interrupts remain masked throughout the bootloader.
    let outcome = unsafe {
        ramcode::program_and_verify_main_page(ramcode, page.flash_page(), data.as_halfwords())
    };
    (outcome == FlashProgramResult::Ok).then_some(())
}

// Consuming this state drops the only bootable entry before touching flash.
struct BeforeErase(Option<manifest::BootableApp>);

impl BeforeErase {
    fn boot(self) -> Option<manifest::VerifiedEntry> {
        self.0.map(|app| app.entry)
    }

    fn invalidate<'a>(
        self,
        ramcode: &'a RamcodeReady,
        erased: &FlashPage,
    ) -> Option<InvalidatedFlash<'a>> {
        program_page(ramcode, PageIndex::MANIFEST, erased)?;
        Some(InvalidatedFlash(ramcode))
    }
}

struct InvalidatedFlash<'a>(&'a RamcodeReady);

impl InvalidatedFlash<'_> {
    fn write_body(&self, page: BodyPage, data: &FlashPage) -> Option<()> {
        program_page(self.0, page.as_page_index(), data)
    }

    fn commit(self, header: &FlashPage) -> Option<manifest::BootableApp> {
        let verified = manifest::verify(header)?;
        program_page(self.0, PageIndex::MANIFEST, header)?;
        Some(verified)
    }
}

#[inline(always)]
pub(super) fn maintenance(hardware: &PolledHardware) -> Option<manifest::VerifiedEntry> {
    let peripherals = hardware.peripherals();
    let (uart, tick) = (&peripherals.uart1, &peripherals.tick);
    let reset_flags = hardware.reset_flags();
    let mut poll_budget = if reset_flags.is_cold_boot() {
        0
    } else {
        RECOVERY_POLLS
    };
    if button::recovery_requested(tick) {
        recovery_led(hardware, true);
        button::wait_for_release(tick);
        poll_budget = MAINTENANCE_POLLS;
    }
    let fallback = BeforeErase(manifest::installed());
    let current_version = fallback.0.as_ref().map(|app| app.version);
    // WRPR is active low. The bootloader occupies the contiguous low bits,
    // so any larger bitmap protects at least one app page. After this guard
    // only Slot A can still be protected.
    const {
        assert!(BOOTLOADER_WRPR_MASK.trailing_ones() == BOOTLOADER_WRPR_MASK.count_ones());
    }
    let protected = !flash::wrpr();
    if protected > BOOTLOADER_WRPR_MASK {
        return fallback.boot();
    }
    // Always allow full recovery with no bootable app. A warm reset with
    // a valid app offers a short rescue window before booting that app.
    if current_version.is_none() {
        poll_budget = MAINTENANCE_POLLS;
    } else if poll_budget == 0 {
        return fallback.boot();
    }
    recovery_led(hardware, true);
    // Only maintenance polls can need the flash writer.
    #[expect(unsafe_code, reason = "copy .ramcode once into reserved SRAM")]
    // SAFETY: this is the sole copy during reset, before any flash write.
    // IRQs are masked and the linker reserves the low 256 bytes of SRAM
    // separately from the stack. The source lies in readable main flash.
    let ramcode = unsafe { flash::copy_ramcode() };

    let mut storage = core::mem::MaybeUninit::<WorkBuf>::uninit();
    let work = init_work_ff(&mut storage);

    // A timeout can still boot the installed app until its manifest is erased.
    let mut remaining = poll_budget;
    let (header, transfer_version) = loop {
        let Some(reply) = exchange(
            uart,
            tick,
            &mut work.rx0,
            Request::Manifest(current_version),
            &mut remaining,
        ) else {
            return fallback.boot();
        };
        let Some(header) = manifest::header(reply.data()) else {
            continue;
        };
        if header.requires_bootloader_write() && protected != 0 {
            // Keep the working app when Slot A cannot be updated.
            return fallback.boot();
        }
        break (reply.data(), reply.echoed_version());
    };

    // Phase 2: invalidate flash manifest page BEFORE programming body page 0.
    // `work.rx1.data()` is still all `0xff`; the verified reply borrows the manifest.
    let invalidated = fallback.invalidate(&ramcode, work.rx1.data())?;
    remaining = MAINTENANCE_POLLS;
    let mut page = BodyPage::FIRST;
    loop {
        let reply = exchange(
            uart,
            tick,
            &mut work.rx1,
            Request::Body(page, transfer_version),
            &mut remaining,
        )?;
        invalidated.write_body(page, reply.data())?;
        let Some(next) = page.next() else { break };
        page = next;
    }

    // Verify full body CRC-16 and entry address BEFORE committing manifest page.
    let installed = invalidated.commit(header)?;

    // Phase 3: transmit 3x CONFIRM frames spaced by >= 10 ms.
    remaining = CONFIRM_COUNT;
    let _ = exchange(
        uart,
        tick,
        &mut work.rx1,
        Request::Confirm(installed.version),
        &mut remaining,
    );
    Some(installed.entry)
}
