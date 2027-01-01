//! Select a boot entry or install an update, committing the manifest last.
use core::iter::repeat_n;

use super::{
    frame::{RxFrame, WorkBuf, init_work_ff},
    hardware::FlashWriter,
    manifest,
    transport::{Request, TransportError, exchange, send_confirmations},
};
use hk32f030m::hal::{
    flash::{self, FlashPage, FlashProgramError},
    startup::PolledHardware,
    time::MillisecondTick,
    usart::Uart1Ready,
};
use lcm_fw::board::boot::{
    SlotInstall, recovery_led, recovery_requested, wait_for_recovery_release,
};
use lcm_protocol::update::{BOOTLOADER_WRPR_MASK, BodyPage, ImageVersion, SLOT_B_BASE};

const MAINTENANCE_POLLS: usize = 600;
const RECOVERY_POLLS: usize = 20;

// Consuming this state drops the only bootable entry before touching flash.
struct BeforeErase(Option<manifest::BootableApp>);

#[expect(dead_code, reason = "preserve failure causes through installation")]
#[derive(Debug)]
enum InstallError {
    Transport(TransportError),
    Flash(FlashProgramError),
    InvalidImage,
    WriteProtected,
}

impl From<TransportError> for InstallError {
    fn from(error: TransportError) -> Self {
        Self::Transport(error)
    }
}

impl From<FlashProgramError> for InstallError {
    fn from(error: FlashProgramError) -> Self {
        Self::Flash(error)
    }
}

struct Transport<'a> {
    uart: &'a Uart1Ready,
    tick: &'a MillisecondTick,
}

struct Installer<'a> {
    transport: Transport<'a>,
    writer: FlashWriter,
}

#[inline(always)]
fn program_page(
    writer: &FlashWriter,
    page: hk32f030m::MainFlashPage,
    data: &FlashPage,
) -> Result<(), FlashProgramError> {
    #[expect(unsafe_code, reason = "program from the SRAM work buffer during reset")]
    // SAFETY: callers supply pages from the SRAM work buffer while interrupts are masked.
    unsafe {
        writer.program(page, data)
    }
}

#[derive(Clone, Copy)]
enum WriteAccess {
    Locked,
    ApplicationOnly,
    Unrestricted,
}

impl WriteAccess {
    fn current() -> Self {
        const {
            assert!(BOOTLOADER_WRPR_MASK.trailing_ones() == BOOTLOADER_WRPR_MASK.count_ones());
        }
        let protected = !flash::wrpr();
        match protected {
            0 => Self::Unrestricted,
            1..=BOOTLOADER_WRPR_MASK => Self::ApplicationOnly,
            _ => Self::Locked,
        }
    }
}

#[derive(Clone, Copy)]
enum InstallTarget {
    Application,
    BootloaderUpdater,
}

impl BeforeErase {
    fn version(&self) -> Option<ImageVersion> {
        self.0.as_ref().map(|app| app.version)
    }

    fn boot(self) -> Option<manifest::VerifiedEntry> {
        self.0.map(|app| app.entry)
    }

    fn invalidate(
        self,
        writer: &FlashWriter,
        erased: &FlashPage,
    ) -> Result<SlotInstall<SLOT_B_BASE>, FlashProgramError> {
        SlotInstall::begin(|page| program_page(writer, page, erased))
    }
}

/// A checked manifest and the wire version needed to request its body pages.
struct InstallOffer<'a> {
    page: &'a FlashPage,
    target: InstallTarget,
    transfer_version: u32,
}

impl InstallOffer<'_> {
    fn commit(
        self,
        slot: SlotInstall<SLOT_B_BASE>,
        writer: &FlashWriter,
    ) -> Result<manifest::BootableApp, InstallError> {
        let app = manifest::verify(self.page).ok_or(InstallError::InvalidImage)?;
        slot.commit(|page| program_page(writer, page, self.page))?;
        Ok(app)
    }
}

struct ApprovedOffer<'a>(InstallOffer<'a>);

impl<'a> InstallOffer<'a> {
    fn approve(self, access: WriteAccess) -> Result<ApprovedOffer<'a>, InstallError> {
        match (access, self.target) {
            (WriteAccess::Unrestricted, _)
            | (WriteAccess::ApplicationOnly, InstallTarget::Application) => Ok(ApprovedOffer(self)),
            _ => Err(InstallError::WriteProtected),
        }
    }
}

impl ApprovedOffer<'_> {
    fn install(
        self,
        fallback: BeforeErase,
        installer: &Installer<'_>,
        frame: &mut RxFrame,
    ) -> Result<manifest::BootableApp, InstallError> {
        let slot = fallback.invalidate(&installer.writer, frame.data())?;
        installer.receive_body(&slot, &self.0, frame)?;
        self.0.commit(slot, &installer.writer)
    }
}

impl Installer<'_> {
    fn receive_offer<'a>(
        &self,
        frame: &'a mut RxFrame,
        current_version: Option<ImageVersion>,
        polls: usize,
    ) -> Result<InstallOffer<'a>, TransportError> {
        let (target, transfer_version) = exchange(
            self.transport.uart,
            self.transport.tick,
            frame,
            Request::Manifest(current_version),
            &mut repeat_n((), polls),
            |reply| {
                manifest::header(reply.data()).map(|header| {
                    let target = if header.requires_bootloader_write() {
                        InstallTarget::BootloaderUpdater
                    } else {
                        InstallTarget::Application
                    };
                    (target, reply.echoed_version())
                })
            },
        )?;
        Ok(InstallOffer {
            page: frame.data(),
            target,
            transfer_version,
        })
    }

    fn receive_body(
        &self,
        slot: &SlotInstall<SLOT_B_BASE>,
        offer: &InstallOffer<'_>,
        frame: &mut RxFrame,
    ) -> Result<(), InstallError> {
        let mut polls = repeat_n((), MAINTENANCE_POLLS);
        BodyPage::all().try_for_each(|page| {
            exchange(
                self.transport.uart,
                self.transport.tick,
                frame,
                Request::Body(page, offer.transfer_version),
                &mut polls,
                |reply| (reply.echoed_version() == offer.transfer_version).then_some(()),
            )?;
            slot.write_body(page.into(), |target| {
                program_page(&self.writer, target, frame.data())
            })?;
            Ok(())
        })
    }
}

#[inline(always)]
pub(super) fn maintenance(hardware: &PolledHardware) -> Option<manifest::VerifiedEntry> {
    let reset_flags = hardware.reset_flags();
    let mut plan = if reset_flags.is_cold_boot() {
        None
    } else {
        core::num::NonZeroUsize::new(RECOVERY_POLLS)
    };
    let requested = recovery_requested(hardware);
    if requested {
        recovery_led(hardware, true);
        wait_for_recovery_release(hardware);
        plan = core::num::NonZeroUsize::new(MAINTENANCE_POLLS);
    }
    let fallback = BeforeErase(manifest::installed());
    let current_version = fallback.version();
    let access = WriteAccess::current();
    if matches!(access, WriteAccess::Locked) {
        return fallback.boot();
    }
    if current_version.is_none() {
        plan = core::num::NonZeroUsize::new(MAINTENANCE_POLLS);
    }
    let Some(polls) = plan else {
        return fallback.boot();
    };
    recovery_led(hardware, true);
    #[expect(unsafe_code, reason = "initialize flash writer once during reset")]
    // SAFETY: this is the only writer initialized during reset.
    let writer = unsafe { FlashWriter::new(hardware) };
    let peripherals = hardware.peripherals();
    let installer = Installer {
        transport: Transport {
            uart: &peripherals.uart1,
            tick: &peripherals.tick,
        },
        writer,
    };
    let mut storage = core::mem::MaybeUninit::<WorkBuf>::uninit();
    let work = init_work_ff(&mut storage);
    let offer = installer
        .receive_offer(&mut work.rx0, current_version, polls.get())
        .map_err(InstallError::from)
        .and_then(|offer| offer.approve(access));
    match offer {
        Err(_) => fallback.boot(),
        Ok(offer) => {
            let installed = offer.install(fallback, &installer, &mut work.rx1).ok()?;
            send_confirmations(
                installer.transport.uart,
                installer.transport.tick,
                &mut work.rx1,
                installed.version,
            );
            Some(installed.entry)
        }
    }
}
