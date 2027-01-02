//! Firmware update state machine and session operations.

use lcm_protocol::bridge::{UPDATE_MAX_ATTEMPTS, UPDATE_RETRY_DELAY_MS, UPDATE_WAIT_TIMEOUT_MS};
use lcm_protocol::update::ImageVersion;

use super::{
    PageDecision, SessionEffects, SessionError, SessionToken, UiSession, UiUpdateError,
    UiUpdatePhase,
};
use crate::protocol::OtaState;

const UPDATE_RECOVERY_TIMEOUT_MS: u32 = UPDATE_WAIT_TIMEOUT_MS;
const UPDATE_READY_TIMEOUT_MS: u32 = 120_000;
const UPDATE_RESTART_BACKOFF_MS: u16 = UPDATE_RETRY_DELAY_MS;
const MAX_AUTOMATIC_RESTARTS: u8 = UPDATE_MAX_ATTEMPTS;
const MAX_MANUAL_RESTARTS: u8 = UPDATE_MAX_ATTEMPTS;
pub(super) const UPDATE_PAGE_COUNT: u8 = lcm_protocol::update::APP_PAGES_U8;

enum Target {
    None,
    Adopted,
    Known(ImageVersion),
}

#[derive(PartialEq, Eq)]
enum FileUploadOutcome {
    None,
    Accepted,
    Interrupted { next_page: u8 },
}

enum Phase {
    Idle,
    Uploading {
        next_page: u8,
        expected_crc16: u16,
    },
    Waiting {
        restarts_left: u8,
        retry_after_ms: u16,
        recovery_remaining_ms: u32,
    },
    Ready {
        remaining_ms: u32,
    },
    Sending {
        remaining_ms: u32,
    },
    Done,
    Error(UiUpdateError),
    ExternalLoading,
}

impl Phase {
    const fn waiting(restarts_left: u8) -> Self {
        Self::Waiting {
            restarts_left,
            retry_after_ms: 0,
            recovery_remaining_ms: UPDATE_RECOVERY_TIMEOUT_MS,
        }
    }

    const fn ready() -> Self {
        Self::Ready {
            remaining_ms: UPDATE_READY_TIMEOUT_MS,
        }
    }

    const fn sending() -> Self {
        Self::Sending {
            remaining_ms: UPDATE_READY_TIMEOUT_MS,
        }
    }

    const fn for_ui(&self) -> UiUpdatePhase {
        match self {
            Self::Idle => UiUpdatePhase::Idle,
            Self::Uploading { .. } => UiUpdatePhase::Uploading,
            Self::Waiting { .. } => UiUpdatePhase::Waiting,
            Self::Ready { .. } => UiUpdatePhase::Ready,
            Self::Sending { .. } => UiUpdatePhase::Sending,
            Self::Done => UiUpdatePhase::Done,
            Self::Error(_) => UiUpdatePhase::Error,
            Self::ExternalLoading => UiUpdatePhase::ExternalLoading,
        }
    }
}

pub(super) struct UpdateFlow {
    target: Target,
    phase: Phase,
    // Only a verified file upload can issue a receipt for page retries.
    file_upload: FileUploadOutcome,
}

impl UpdateFlow {
    pub(super) const fn idle() -> Self {
        Self {
            target: Target::None,
            phase: Phase::Idle,
            file_upload: FileUploadOutcome::None,
        }
    }

    pub(super) fn reopen(&mut self, ota_state: OtaState) -> bool {
        match self.phase {
            Phase::Uploading { .. } => {
                *self = Self::idle();
                true
            }
            Phase::Idle | Phase::Done | Phase::Error(_) => {
                // A new UI session can adopt active work. Terminal results belong
                // to the session that observed them.
                *self = Self::adopt_active(ota_state);
                false
            }
            Phase::Waiting { .. }
            | Phase::Ready { .. }
            | Phase::Sending { .. }
            | Phase::ExternalLoading => false,
        }
    }

    fn adopt_active(ota_state: OtaState) -> Self {
        match ota_state {
            OtaState::Idle | OtaState::Done | OtaState::Error => Self::idle(),
            OtaState::Loading | OtaState::Armed | OtaState::Sending => Self::adopt(ota_state),
        }
    }

    fn adopt(ota_state: OtaState) -> Self {
        let (target, phase) = match ota_state {
            OtaState::Idle => return Self::idle(),
            OtaState::Loading => (Target::None, Phase::ExternalLoading),
            OtaState::Armed => (Target::Adopted, Phase::ready()),
            OtaState::Sending => (Target::Adopted, Phase::sending()),
            OtaState::Done => (Target::Adopted, Phase::Done),
            OtaState::Error => (Target::Adopted, Phase::Error(UiUpdateError::FirmwareFailed)),
        };
        Self {
            target,
            phase,
            file_upload: FileUploadOutcome::None,
        }
    }

    fn interrupt_upload(&mut self, next_page: u8) {
        self.file_upload = FileUploadOutcome::Interrupted { next_page };
        self.phase = Phase::Error(UiUpdateError::Interrupted);
    }

    fn observe(&mut self, ota_state: OtaState, pages_sent: u8, confirm_version: u32) {
        match self.phase {
            Phase::Idle => *self = Self::adopt_active(ota_state),
            Phase::Uploading { next_page, .. } => {
                if ota_state != OtaState::Loading {
                    self.interrupt_upload(next_page);
                }
            }
            Phase::Done | Phase::Error(_) => {}
            Phase::ExternalLoading => {
                if ota_state != OtaState::Loading {
                    *self = Self::adopt(ota_state);
                }
            }
            Phase::Waiting { .. } | Phase::Ready { .. } | Phase::Sending { .. } => {
                match ota_state {
                    OtaState::Sending => {
                        if !matches!(self.phase, Phase::Sending { .. }) {
                            self.phase = Phase::sending();
                        }
                    }
                    OtaState::Done => {
                        let version_matches = match self.target {
                            Target::None => false,
                            Target::Adopted => true,
                            Target::Known(version) => version.get() == confirm_version,
                        };
                        self.phase = if version_matches && pages_sent == UPDATE_PAGE_COUNT {
                            Phase::Done
                        } else {
                            Phase::Error(UiUpdateError::VersionMismatch)
                        };
                    }
                    OtaState::Error => self.phase = Phase::Error(UiUpdateError::FirmwareFailed),
                    OtaState::Idle | OtaState::Loading => {
                        self.phase = Phase::Error(UiUpdateError::Interrupted);
                    }
                    OtaState::Armed => {
                        if matches!(self.phase, Phase::Sending { .. }) {
                            self.phase = Phase::Error(UiUpdateError::Unconfirmed);
                        }
                    }
                }
            }
        }
    }

    fn tick(&mut self, elapsed_ms: u16, ota_state: OtaState, pages_sent: u8) -> bool {
        let elapsed = u32::from(elapsed_ms);
        match &mut self.phase {
            Phase::Waiting {
                restarts_left,
                retry_after_ms,
                recovery_remaining_ms,
            } => {
                if elapsed >= *recovery_remaining_ms {
                    self.phase = Phase::Error(UiUpdateError::Unconfirmed);
                    return false;
                }
                *recovery_remaining_ms = recovery_remaining_ms.saturating_sub(elapsed);
                if ota_state == OtaState::Armed && pages_sent == 0 {
                    if elapsed_ms < *retry_after_ms {
                        *retry_after_ms = retry_after_ms.saturating_sub(elapsed_ms);
                    } else if *restarts_left == 0 {
                        self.phase = Phase::ready();
                    } else {
                        *restarts_left = restarts_left.saturating_sub(1);
                        *retry_after_ms = UPDATE_RESTART_BACKOFF_MS;
                        return true;
                    }
                }
            }
            Phase::Ready { remaining_ms } | Phase::Sending { remaining_ms } => {
                if elapsed >= *remaining_ms {
                    self.phase = Phase::Error(UiUpdateError::Unconfirmed);
                } else {
                    *remaining_ms = remaining_ms.saturating_sub(elapsed);
                }
            }
            Phase::Idle
            | Phase::Uploading { .. }
            | Phase::Done
            | Phase::Error(_)
            | Phase::ExternalLoading => {}
        }
        false
    }
}

impl UiSession {
    pub(crate) fn begin_image(
        &mut self,
        token: SessionToken,
        version: u32,
        crc16: u16,
        update_busy: bool,
        settings_busy: bool,
    ) -> Result<(), SessionError> {
        if !self.touch(token) {
            return Err(SessionError::StaleToken);
        }
        let version = ImageVersion::try_new(version).ok_or(SessionError::InvalidImage)?;
        let ui_update_busy = match self.update.phase {
            Phase::Idle | Phase::Done | Phase::Error(_) => false,
            Phase::Uploading { .. }
            | Phase::Waiting { .. }
            | Phase::Ready { .. }
            | Phase::Sending { .. }
            | Phase::ExternalLoading => true,
        };
        if update_busy || settings_busy || ui_update_busy {
            return Err(SessionError::Busy);
        }
        self.update = UpdateFlow {
            target: Target::Known(version),
            phase: Phase::Uploading {
                next_page: 0,
                expected_crc16: crc16,
            },
            file_upload: FileUploadOutcome::None,
        };
        Ok(())
    }

    pub(crate) fn accept_page(
        &mut self,
        token: SessionToken,
        page: u8,
    ) -> Result<PageDecision, SessionError> {
        if !self.touch(token) {
            return Err(SessionError::StaleToken);
        }
        if page >= UPDATE_PAGE_COUNT {
            return Err(SessionError::PageOutOfRange);
        }
        let Phase::Uploading {
            next_page,
            expected_crc16,
        } = &mut self.update.phase
        else {
            return if self.update.file_upload == FileUploadOutcome::Accepted {
                Ok(PageDecision::Duplicate)
            } else {
                Err(SessionError::NotUploading)
            };
        };
        if page < *next_page {
            return Ok(PageDecision::Duplicate);
        }
        if page != *next_page {
            return Err(SessionError::PageOutOfOrder);
        }
        *next_page = next_page.saturating_add(1);
        if *next_page == UPDATE_PAGE_COUNT {
            Ok(PageDecision::Complete {
                crc16: *expected_crc16,
            })
        } else {
            Ok(PageDecision::Accepted)
        }
    }

    pub(crate) fn image_armed(
        &mut self,
        token: SessionToken,
        armed: bool,
    ) -> Result<(), SessionError> {
        if !self.touch(token) {
            return Err(SessionError::StaleToken);
        }
        let Phase::Uploading {
            next_page: UPDATE_PAGE_COUNT,
            ..
        } = self.update.phase
        else {
            return Err(SessionError::NotUploading);
        };
        if armed {
            self.update.file_upload = FileUploadOutcome::Accepted;
            self.update.phase = Phase::waiting(MAX_AUTOMATIC_RESTARTS);
        } else {
            self.update.interrupt_upload(UPDATE_PAGE_COUNT);
        }
        Ok(())
    }

    pub(crate) fn embedded_armed(
        &mut self,
        token: SessionToken,
        version: ImageVersion,
    ) -> Result<(), SessionError> {
        if !self.touch(token) {
            return Err(SessionError::StaleToken);
        }
        self.update = UpdateFlow {
            target: Target::Known(version),
            phase: Phase::waiting(MAX_AUTOMATIC_RESTARTS),
            file_upload: FileUploadOutcome::None,
        };
        Ok(())
    }

    pub(crate) fn retry_recovery(&mut self, token: SessionToken) -> Result<(), SessionError> {
        if !self.touch(token) {
            return Err(SessionError::StaleToken);
        }
        if !matches!(self.update.phase, Phase::Ready { .. }) {
            return Err(SessionError::NotReady);
        }
        self.update.phase = Phase::waiting(MAX_MANUAL_RESTARTS);
        Ok(())
    }

    pub(crate) fn reset_update(&mut self, token: SessionToken) -> Result<(), SessionError> {
        if !self.touch(token) {
            return Err(SessionError::StaleToken);
        }
        self.update = UpdateFlow::idle();
        Ok(())
    }

    pub(crate) const fn update_phase(&self) -> UiUpdatePhase {
        self.update.phase.for_ui()
    }

    pub(crate) const fn update_error(&self) -> UiUpdateError {
        match self.update.phase {
            Phase::Error(error) => error,
            _ => UiUpdateError::None,
        }
    }

    pub(crate) const fn target_version(&self) -> u32 {
        match self.update.target {
            Target::Known(version) => version.get(),
            Target::None | Target::Adopted => 0,
        }
    }

    pub(crate) const fn watching_existing(&self) -> bool {
        matches!(self.update.target, Target::Adopted)
    }

    pub(crate) const fn upload_page(&self) -> u8 {
        if let Phase::Uploading { next_page, .. } = self.update.phase {
            return next_page;
        }
        match self.update.file_upload {
            FileUploadOutcome::None => 0,
            FileUploadOutcome::Accepted => UPDATE_PAGE_COUNT,
            FileUploadOutcome::Interrupted { next_page } => next_page,
        }
    }

    pub(crate) fn fail_upload(&mut self, token: SessionToken) -> Result<(), SessionError> {
        if !self.touch(token) {
            return Err(SessionError::StaleToken);
        }
        let Phase::Uploading { next_page, .. } = self.update.phase else {
            return Err(SessionError::NotUploading);
        };
        self.update.interrupt_upload(next_page);
        Ok(())
    }

    pub(crate) fn advance(
        &mut self,
        elapsed_ms: u16,
        ota_state: OtaState,
        pages_sent: u8,
        confirm_version: u32,
    ) -> SessionEffects {
        let mut effects = SessionEffects::default();
        let elapsed = u32::from(elapsed_ms);
        if self.active_token != 0 {
            if elapsed >= self.lease_remaining_ms {
                self.active_token = 0;
                self.lease_remaining_ms = 0;
                effects.cancel_settings = self.settings.cancel();
                if matches!(self.update.phase, Phase::Uploading { .. }) {
                    self.update = UpdateFlow::idle();
                    effects.reset_update = true;
                    return effects;
                }
            } else {
                self.lease_remaining_ms = self.lease_remaining_ms.saturating_sub(elapsed);
            }
        }

        if self.active_token != 0 || !matches!(self.update.phase, Phase::Idle) {
            self.update.observe(ota_state, pages_sent, confirm_version);
        }
        effects.enter_ota = self.update.tick(elapsed_ms, ota_state, pages_sent);
        effects
    }
}
