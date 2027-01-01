//! Select a boot entry or install an update, committing the manifest last.
use super::{
    frame::{WorkBuf, init_work_ff},
    manifest,
    transport::{Request, exchange},
};
use hk32f030m::{
    MainFlashPage,
    hal::{
        flash::{self, FlashPage, FlashProgramError, RamcodeReady},
        startup::PolledHardware,
    },
};
use lcm_fw::board::boot::{
    SlotInstall, recovery_led, recovery_requested, wait_for_recovery_release,
};
use lcm_protocol::update::{BOOTLOADER_WRPR_MASK, BodyPage, SLOT_B_BASE};

const MAINTENANCE_POLLS: u32 = 600;
const RECOVERY_POLLS: u32 = 20;
const CONFIRM_COUNT: u32 = 3;

mod ramcode {
    hk32f030m::flash_ramcode!();
}

#[inline(never)]
fn program_page(
    ramcode: &RamcodeReady,
    page: MainFlashPage,
    data: &FlashPage,
) -> Result<(), FlashProgramError> {
    #[expect(unsafe_code, reason = "invoke .ramcode page writer with IRQs disabled")]
    // SAFETY: SlotInstall supplies only application pages; RAMcode is resident,
    // data is in its SRAM work buffer, and interrupts remain masked.
    unsafe {
        ramcode::program_and_verify_main_page(ramcode, page, data.as_halfwords())
    }
}

// Consuming this state drops the only bootable entry before touching flash.
struct BeforeErase(Option<manifest::BootableApp>);

impl BeforeErase {
    fn boot(self) -> Option<manifest::VerifiedEntry> {
        self.0.map(|app| app.entry)
    }

    fn invalidate(
        self,
        ramcode: &RamcodeReady,
        erased: &FlashPage,
    ) -> Option<SlotInstall<SLOT_B_BASE>> {
        SlotInstall::begin(|page| program_page(ramcode, page, erased)).ok()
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
    if recovery_requested(hardware) {
        recovery_led(hardware, true);
        wait_for_recovery_release(hardware);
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
    BodyPage::all().try_fold(MAINTENANCE_POLLS, |mut remaining, page| {
        let reply = exchange(
            uart,
            tick,
            &mut work.rx1,
            Request::Body(page, transfer_version),
            &mut remaining,
        )?;
        invalidated
            .write_body(page.into(), |target| {
                program_page(&ramcode, target, reply.data())
            })
            .ok()?;
        Some(remaining)
    })?;

    // Verify full body CRC-16 and entry address BEFORE committing manifest page.
    let installed = manifest::verify(header)?;
    invalidated
        .commit(|page| program_page(&ramcode, page, header))
        .ok()?;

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
