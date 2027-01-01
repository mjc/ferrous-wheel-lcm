//! Select a boot entry or install an update, committing the manifest last.
use core::{iter::repeat_n, mem::MaybeUninit, num::NonZeroUsize};

use super::{
    frame::{RxFrame, WorkBuf, init_work_ff},
    hardware::{FlashInit, FlashWriter, WriteAccess},
    manifest::{self, BootableApp, Error as ManifestError, Header, VerifiedEntry},
    transport::{Request, Transport, TransportError},
};
use hk32f030m::hal::{flash::FlashProgramError, startup::PolledHardware};
use lcm_fw::board::boot::{
    SlotInstall, recovery_led, recovery_requested, wait_for_recovery_release,
};
use lcm_protocol::update::{BodyPage, ImageVersion, SLOT_B_BASE};

const MAINTENANCE_POLLS: NonZeroUsize = NonZeroUsize::new(600).unwrap();
const RECOVERY_POLLS: NonZeroUsize = NonZeroUsize::new(20).unwrap();

#[expect(dead_code, reason = "preserve failure causes through installation")]
#[derive(Debug)]
enum InstallError {
    Transport(TransportError),
    Flash(FlashProgramError),
    Manifest(ManifestError),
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

impl From<ManifestError> for InstallError {
    fn from(error: ManifestError) -> Self {
        Self::Manifest(error)
    }
}

/// Only this state can boot the old image. Invalidation consumes it.
struct BeforeErase(Option<BootableApp>);

impl BeforeErase {
    #[inline(always)]
    fn version(&self) -> Option<ImageVersion> {
        self.0.as_ref().map(|app| app.version)
    }

    fn boot(self) -> Option<VerifiedEntry> {
        self.0.map(|app| app.entry)
    }

    fn invalidate(
        self,
        writer: &FlashWriter,
        erased: &RxFrame,
    ) -> Result<SlotInstall<SLOT_B_BASE>, FlashProgramError> {
        writer.begin(erased)
    }
}

struct InstallOffer<'a> {
    frame: &'a RxFrame,
    header: Header,
}

/// The borrowed manifest frame preserves the wire version separately from parsed image metadata.
struct ApprovedOffer<'a>(&'a RxFrame);

impl<'a> InstallOffer<'a> {
    fn approve(self, access: WriteAccess) -> Result<ApprovedOffer<'a>, InstallError> {
        if self.header.requires_unlocked_flash() && access.any_page_locked() {
            Err(InstallError::WriteProtected)
        } else {
            Ok(ApprovedOffer(self.frame))
        }
    }
}

impl ApprovedOffer<'_> {
    fn install(
        self,
        fallback: BeforeErase,
        installer: &Installer<'_>,
        frame: &mut RxFrame,
    ) -> Result<BootableApp, InstallError> {
        // The second frame still contains erased bytes. Invalidation consumes
        // fallback before recycling this frame for body pages.
        let slot = fallback.invalidate(&installer.writer, frame)?;
        installer.receive_body(&slot, self.0.echoed_version(), frame)?;
        let app = manifest::verify(self.0.data())?;
        installer.writer.commit(slot, self.0)?;
        Ok(app)
    }
}

struct Installer<'a> {
    transport: Transport<'a>,
    writer: FlashWriter,
}

impl Installer<'_> {
    fn receive_offer<'a>(
        &self,
        frame: &'a mut RxFrame,
        current: Option<ImageVersion>,
        polls: NonZeroUsize,
    ) -> Result<InstallOffer<'a>, InstallError> {
        let header = self.transport.request(
            frame,
            Request::Manifest(current),
            &mut repeat_n((), polls.get()),
            |reply| manifest::header(reply.data()),
        )?;
        Ok(InstallOffer { frame, header })
    }

    fn receive_body(
        &self,
        slot: &SlotInstall<SLOT_B_BASE>,
        version: u32,
        frame: &mut RxFrame,
    ) -> Result<(), InstallError> {
        let mut polls = repeat_n((), MAINTENANCE_POLLS.get());
        BodyPage::all().try_for_each(|page| {
            let reply = self
                .transport
                .receive_page(frame, page, version, &mut polls)?;
            self.writer
                .write_body(slot, page, reply)
                .map_err(InstallError::from)
        })
    }
}

fn recovery_window(hardware: &PolledHardware) -> Option<NonZeroUsize> {
    let rescue = (!hardware.reset_flags().is_cold_boot()).then_some(RECOVERY_POLLS);
    if recovery_requested(hardware) {
        recovery_led(hardware, true);
        wait_for_recovery_release(hardware);
        Some(MAINTENANCE_POLLS)
    } else {
        rescue
    }
}

#[inline(always)]
pub(super) fn maintenance(hardware: &PolledHardware, flash: FlashInit) -> Option<VerifiedEntry> {
    let window = recovery_window(hardware);
    let fallback = BeforeErase(manifest::installed());
    let access = WriteAccess::current();
    let current = fallback.version();
    // A missing image gets the full recovery window even on a cold boot.
    let polls = match (access.application_locked(), current, window) {
        (false, None, _) => MAINTENANCE_POLLS,
        (false, _, Some(polls)) => polls,
        _ => return fallback.boot(),
    };

    recovery_led(hardware, true);
    let installer = Installer {
        transport: Transport(hardware.peripherals()),
        writer: flash.prepare(),
    };
    let mut storage = MaybeUninit::<WorkBuf>::uninit();
    let work = init_work_ff(&mut storage);

    let Ok(offer) = installer.receive_offer(&mut work.rx0, current, polls) else {
        return fallback.boot();
    };
    match offer.approve(access) {
        Err(_) => fallback.boot(),
        Ok(offer) => {
            let installed = offer.install(fallback, &installer, &mut work.rx1).ok()?;
            installer
                .transport
                .send_confirmations(&mut work.rx1, installed.version);
            Some(installed.entry)
        }
    }
}
