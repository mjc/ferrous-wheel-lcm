//! Select a boot entry or install an update, committing the manifest last.
use core::iter::{RepeatN, repeat_n};

use super::{
    frame::{RxFrame, WorkBuf, init_work_ff},
    manifest,
    transport::{Request, exchange, send_confirmations},
};
use hk32f030m::{
    MainFlashPage,
    hal::{
        flash::{self, FlashPage, FlashProgramError, RamcodeReady},
        startup::PolledHardware,
        time::MillisecondTick,
        usart::Uart1Ready,
    },
};
use lcm_fw::board::boot::{
    SlotInstall, recovery_led, recovery_requested, wait_for_recovery_release,
};
use lcm_protocol::update::{BOOTLOADER_WRPR_MASK, BodyPage, ImageVersion, SLOT_B_BASE};

const MAINTENANCE_POLLS: usize = 600;
const RECOVERY_POLLS: usize = 20;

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

/// A checked manifest and the wire version needed to request its body pages.
struct InstallOffer<'a> {
    page: &'a FlashPage,
    requires_bootloader_write: bool,
    transfer_version: u32,
}

impl InstallOffer<'_> {
    fn commit(
        self,
        slot: SlotInstall<SLOT_B_BASE>,
        ramcode: &RamcodeReady,
    ) -> Option<manifest::BootableApp> {
        let app = manifest::verify(self.page)?;
        slot.commit(|page| program_page(ramcode, page, self.page))
            .ok()?;
        Some(app)
    }
}

#[inline]
fn receive_offer<'a>(
    uart: &Uart1Ready,
    tick: &MillisecondTick,
    frame: &'a mut RxFrame,
    current_version: Option<ImageVersion>,
    remaining: &mut RepeatN<()>,
) -> Option<InstallOffer<'a>> {
    let (requires_bootloader_write, transfer_version) = loop {
        let reply = exchange(
            uart,
            tick,
            frame,
            Request::Manifest(current_version),
            remaining,
        )?;
        if let Some(manifest) = manifest::header(reply.data()) {
            break (manifest.requires_bootloader_write(), reply.echoed_version());
        }
    };
    Some(InstallOffer {
        page: frame.data(),
        requires_bootloader_write,
        transfer_version,
    })
}

#[inline]
fn receive_body(
    slot: &SlotInstall<SLOT_B_BASE>,
    offer: &InstallOffer<'_>,
    uart: &Uart1Ready,
    tick: &MillisecondTick,
    ramcode: &RamcodeReady,
    frame: &mut RxFrame,
) -> Option<()> {
    BodyPage::all()
        .try_fold(repeat_n((), MAINTENANCE_POLLS), |mut remaining, page| {
            let reply = exchange(
                uart,
                tick,
                frame,
                Request::Body(page, offer.transfer_version),
                &mut remaining,
            )?;
            slot.write_body(page.into(), |target| {
                program_page(ramcode, target, reply.data())
            })
            .ok()?;
            Some(remaining)
        })
        .map(|_| ())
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
    let Some(offer) = receive_offer(
        uart,
        tick,
        &mut work.rx0,
        current_version,
        &mut repeat_n((), poll_budget),
    ) else {
        return fallback.boot();
    };
    if offer.requires_bootloader_write && protected != 0 {
        return fallback.boot();
    }

    // The offer keeps the manifest in rx0. Use the erased data from rx1 to
    // invalidate the installed manifest before reusing rx1 for body pages.
    let slot = fallback.invalidate(&ramcode, work.rx1.data())?;
    receive_body(&slot, &offer, uart, tick, &ramcode, &mut work.rx1)?;

    // Verify full body CRC-16 and entry address BEFORE committing manifest page.
    let installed = offer.commit(slot, &ramcode)?;

    // Phase 3: transmit 3x CONFIRM frames spaced by >= 10 ms.
    send_confirmations(uart, tick, &mut work.rx1, installed.version);
    Some(installed.entry)
}
