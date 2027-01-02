//! Select a boot entry or install an update, committing the manifest last.
use core::{iter::repeat_n, num::NonZeroUsize};

use super::{
    frame::{FrameBuffer, RxFrame},
    hardware::{FlashInit, FlashWriter, WriteAccess},
    manifest::{self, BootableApp, Error as ManifestError, Header, VerifiedEntry},
    transport::{Request, Transport, TransportError},
};
use hk32f030m::hal::{flash::FlashProgramError, startup::PolledHardware};
use lcm_fw::board::boot::{
    BodyComplete, SlotInstall, recovery_led, recovery_requested, wait_for_recovery_release,
};
use lcm_protocol::update::{ImageVersion, SLOT_B_BASE};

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
        writer: &mut FlashWriter<'_>,
    ) -> Result<SlotInstall<SLOT_B_BASE>, FlashProgramError> {
        writer.begin()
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
        installer: &mut Installer<'_>,
        frame: &mut FrameBuffer,
    ) -> Result<BootableApp, InstallError> {
        // Invalidation consumes fallback before any body page is written.
        let slot = fallback.invalidate(&mut installer.writer)?;
        let body = installer.receive_body(slot, self.0.echoed_version(), frame)?;
        let app = manifest::verify(installer.writer.flash(), self.0.data())?;
        installer.writer.commit(body, self.0)?;
        Ok(app)
    }
}

struct Installer<'a> {
    transport: Transport<'a>,
    writer: FlashWriter<'a>,
}

impl Installer<'_> {
    fn receive_offer<'a>(
        &self,
        frame: &'a mut FrameBuffer,
        current: Option<ImageVersion>,
        polls: NonZeroUsize,
    ) -> Result<InstallOffer<'a>, InstallError> {
        let (frame, header) = self.transport.request(
            frame,
            Request::Manifest(current),
            &mut repeat_n((), polls.get()),
            |reply| manifest::header(self.writer.flash(), reply.data()),
        )?;
        Ok(InstallOffer { frame, header })
    }

    fn receive_body(
        &mut self,
        slot: SlotInstall<SLOT_B_BASE>,
        version: u32,
        frame: &mut FrameBuffer,
    ) -> Result<BodyComplete<SLOT_B_BASE>, InstallError> {
        let mut polls = repeat_n((), MAINTENANCE_POLLS.get());
        slot.write_body(|slot, page| {
            let reply = self
                .transport
                .receive_page(frame, page, version, &mut polls)?;
            self.writer
                .write_body_page(slot, page, reply)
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
pub(super) fn maintenance(hardware: &mut PolledHardware, init: FlashInit) -> Option<VerifiedEntry> {
    let window = recovery_window(hardware);
    let fallback = BeforeErase(manifest::installed(hardware.flash()));
    let access = WriteAccess::current();
    let current = fallback.version();
    // A missing image gets the full recovery window even on a cold boot.
    let polls = match (access.application_locked(), current, window) {
        (false, None, _) => MAINTENANCE_POLLS,
        (false, _, Some(polls)) => polls,
        _ => {
            // Keep recovery contiguous in Reset. This layout saves 12 bytes on
            // Thumb-1 even though a normal cold boot takes this early exit.
            core::hint::cold_path();
            return fallback.boot();
        }
    };

    recovery_led(hardware, true);
    let (peripherals, flash) = hardware.peripherals_and_flash();
    let mut installer = Installer {
        transport: Transport(peripherals),
        writer: init.prepare(flash),
    };

    let mut manifest = FrameBuffer::new();
    let Ok(offer) = installer.receive_offer(&mut manifest, current, polls) else {
        return fallback.boot();
    };
    match offer.approve(access) {
        Err(_) => fallback.boot(),
        Ok(offer) => {
            let mut body = FrameBuffer::new();
            let installed = offer.install(fallback, &mut installer, &mut body).ok()?;
            installer
                .transport
                .send_confirmations(&mut body, installed.version);
            Some(installed.entry)
        }
    }
}
