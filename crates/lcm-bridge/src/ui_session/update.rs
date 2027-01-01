//! Firmware update state machine and session operations.

use super::{
    PageDecision, SessionEffects, SessionError, SessionToken, UiSession, UiUpdateError,
    UiUpdatePhase,
};
use crate::protocol::OtaState;

const UPDATE_RECOVERY_TIMEOUT_MS: u32 = 45_000;
const UPDATE_READY_TIMEOUT_MS: u32 = 120_000;
const UPDATE_RESTART_BACKOFF_MS: u16 = 1_500;
const MAX_AUTOMATIC_RESTARTS: u8 = 6;
const MAX_MANUAL_RESTARTS: u8 = 6;
pub(super) const UPDATE_PAGE_COUNT: u8 = lcm_protocol::update::APP_PAGES_U8;

#[derive(Clone, Copy)]
pub(super) struct UpdateFlow {
    pub(super) phase: UiUpdatePhase,
    pub(super) error: UiUpdateError,
    pub(super) target_version: u32,
    pub(super) expected_crc16: u16,
    pub(super) next_page: u8,
    pub(super) complete_upload_accepted: bool,
    pub(super) restarts_left: u8,
    pub(super) retry_after_ms: u16,
    pub(super) recovery_remaining_ms: u32,
    pub(super) ready_remaining_ms: u32,
    pub(super) watching_existing: bool,
}

impl UpdateFlow {
    pub(super) const fn idle() -> Self {
        Self {
            phase: UiUpdatePhase::Idle,
            error: UiUpdateError::None,
            target_version: 0,
            expected_crc16: 0,
            next_page: 0,
            complete_upload_accepted: false,
            restarts_left: 0,
            retry_after_ms: 0,
            recovery_remaining_ms: 0,
            ready_remaining_ms: 0,
            watching_existing: false,
        }
    }

    fn begin_waiting(&mut self, target_version: u32, crc16: u16, restarts: u8) {
        self.phase = UiUpdatePhase::Waiting;
        self.error = UiUpdateError::None;
        self.target_version = target_version;
        self.expected_crc16 = crc16;
        self.restarts_left = restarts;
        self.retry_after_ms = 0;
        self.recovery_remaining_ms = UPDATE_RECOVERY_TIMEOUT_MS;
        self.ready_remaining_ms = 0;
        self.watching_existing = false;
    }

    pub(super) fn adopt(&mut self, ota_state: OtaState) {
        *self = match ota_state {
            OtaState::Idle => Self::idle(),
            OtaState::Loading => Self {
                phase: UiUpdatePhase::ExternalLoading,
                ..Self::idle()
            },
            OtaState::Armed => Self {
                phase: UiUpdatePhase::Ready,
                ready_remaining_ms: UPDATE_READY_TIMEOUT_MS,
                watching_existing: true,
                ..Self::idle()
            },
            OtaState::Sending => Self {
                phase: UiUpdatePhase::Sending,
                ready_remaining_ms: UPDATE_READY_TIMEOUT_MS,
                watching_existing: true,
                ..Self::idle()
            },
            OtaState::Done => Self {
                phase: UiUpdatePhase::Done,
                watching_existing: true,
                ..Self::idle()
            },
            OtaState::Error => Self {
                phase: UiUpdatePhase::Error,
                error: UiUpdateError::FirmwareFailed,
                watching_existing: true,
                ..Self::idle()
            },
        };
    }

    fn observe(&mut self, ota_state: OtaState, pages_sent: u8, confirm_version: u32) {
        match self.phase {
            UiUpdatePhase::Idle => {
                if matches!(
                    ota_state,
                    OtaState::Loading | OtaState::Armed | OtaState::Sending
                ) {
                    self.adopt(ota_state);
                }
            }
            UiUpdatePhase::Uploading => {
                if ota_state != OtaState::Loading {
                    self.error = UiUpdateError::Interrupted;
                    self.phase = UiUpdatePhase::Error;
                }
            }
            UiUpdatePhase::Done | UiUpdatePhase::Error => {}
            UiUpdatePhase::ExternalLoading => match ota_state {
                OtaState::Loading => {}
                state => self.adopt(state),
            },
            UiUpdatePhase::Waiting | UiUpdatePhase::Ready | UiUpdatePhase::Sending => {
                match ota_state {
                    OtaState::Sending => {
                        if self.phase != UiUpdatePhase::Sending {
                            self.ready_remaining_ms = UPDATE_READY_TIMEOUT_MS;
                        }
                        self.phase = UiUpdatePhase::Sending;
                    }
                    OtaState::Done => {
                        let version_matches = self.watching_existing
                            || (self.target_version != 0 && confirm_version == self.target_version);
                        self.phase = if version_matches && pages_sent == UPDATE_PAGE_COUNT {
                            UiUpdatePhase::Done
                        } else {
                            self.error = UiUpdateError::VersionMismatch;
                            UiUpdatePhase::Error
                        };
                    }
                    OtaState::Error => {
                        self.error = UiUpdateError::FirmwareFailed;
                        self.phase = UiUpdatePhase::Error;
                    }
                    OtaState::Idle | OtaState::Loading => {
                        self.error = UiUpdateError::Interrupted;
                        self.phase = UiUpdatePhase::Error;
                    }
                    OtaState::Armed => {
                        if self.phase == UiUpdatePhase::Sending {
                            self.error = UiUpdateError::Unconfirmed;
                            self.phase = UiUpdatePhase::Error;
                        }
                    }
                }
            }
        }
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
        if version == 0 {
            return Err(SessionError::InvalidImage);
        }
        let ui_update_busy = matches!(
            self.update.phase,
            UiUpdatePhase::Uploading
                | UiUpdatePhase::Waiting
                | UiUpdatePhase::Ready
                | UiUpdatePhase::Sending
                | UiUpdatePhase::ExternalLoading
        );
        if update_busy || settings_busy || ui_update_busy {
            return Err(SessionError::Busy);
        }
        self.update = UpdateFlow {
            phase: UiUpdatePhase::Uploading,
            target_version: version,
            expected_crc16: crc16,
            next_page: 0,
            ..UpdateFlow::idle()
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
        if self.update.complete_upload_accepted
            && matches!(
                self.update.phase,
                UiUpdatePhase::Waiting
                    | UiUpdatePhase::Ready
                    | UiUpdatePhase::Sending
                    | UiUpdatePhase::Done
                    | UiUpdatePhase::Error
            )
            && self.update.next_page == UPDATE_PAGE_COUNT
            && page < self.update.next_page
        {
            return Ok(PageDecision::Duplicate);
        }
        if self.update.phase != UiUpdatePhase::Uploading {
            return Err(SessionError::NotUploading);
        }
        if page < self.update.next_page {
            return Ok(PageDecision::Duplicate);
        }
        if page != self.update.next_page {
            return Err(SessionError::PageOutOfOrder);
        }
        self.update.next_page = self.update.next_page.saturating_add(1);
        if self.update.next_page == UPDATE_PAGE_COUNT {
            Ok(PageDecision::Complete {
                crc16: self.update.expected_crc16,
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
        if self.update.phase != UiUpdatePhase::Uploading
            || self.update.next_page != UPDATE_PAGE_COUNT
        {
            return Err(SessionError::NotUploading);
        }
        if armed {
            self.update.complete_upload_accepted = true;
            self.update.begin_waiting(
                self.update.target_version,
                self.update.expected_crc16,
                MAX_AUTOMATIC_RESTARTS,
            );
        } else {
            self.update.error = UiUpdateError::Interrupted;
            self.update.phase = UiUpdatePhase::Error;
        }
        Ok(())
    }

    pub(crate) fn embedded_armed(
        &mut self,
        token: SessionToken,
        version: u32,
        update_busy: bool,
        settings_busy: bool,
    ) -> Result<(), SessionError> {
        if !self.touch(token) {
            return Err(SessionError::StaleToken);
        }
        if update_busy || settings_busy {
            return Err(SessionError::Busy);
        }
        self.update
            .begin_waiting(version, 0, MAX_AUTOMATIC_RESTARTS);
        Ok(())
    }

    pub(crate) fn retry_recovery(&mut self, token: SessionToken) -> Result<(), SessionError> {
        if !self.touch(token) {
            return Err(SessionError::StaleToken);
        }
        if self.update.phase != UiUpdatePhase::Ready {
            return Err(SessionError::NotReady);
        }
        let watching_existing = self.update.watching_existing;
        self.update.begin_waiting(
            self.update.target_version,
            self.update.expected_crc16,
            MAX_MANUAL_RESTARTS,
        );
        // An adopted update has no target version to compare on completion.
        self.update.watching_existing = watching_existing;
        Ok(())
    }

    pub(crate) fn reset_update(&mut self, token: SessionToken) -> Result<(), SessionError> {
        if !self.touch(token) {
            return Err(SessionError::StaleToken);
        }
        self.update = UpdateFlow::idle();
        Ok(())
    }

    pub(crate) fn update_phase(&self) -> UiUpdatePhase {
        self.update.phase
    }

    pub(crate) const fn update_error(&self) -> UiUpdateError {
        self.update.error
    }

    pub(crate) const fn target_version(&self) -> u32 {
        self.update.target_version
    }

    pub(crate) const fn watching_existing(&self) -> bool {
        self.update.watching_existing
    }

    pub(crate) const fn upload_page(&self) -> u8 {
        self.update.next_page
    }

    pub(crate) fn fail_upload(&mut self, token: SessionToken) -> Result<(), SessionError> {
        if !self.touch(token) {
            return Err(SessionError::StaleToken);
        }
        if self.update.phase != UiUpdatePhase::Uploading {
            return Err(SessionError::NotUploading);
        }
        self.update.error = UiUpdateError::Interrupted;
        self.update.phase = UiUpdatePhase::Error;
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
                if self.update.phase == UiUpdatePhase::Uploading {
                    self.update = UpdateFlow::idle();
                    effects.reset_update = true;
                }
            } else {
                self.lease_remaining_ms = self.lease_remaining_ms.saturating_sub(elapsed);
            }
        }

        if effects.reset_update {
            return effects;
        }
        if self.active_token != 0 || self.update.phase != UiUpdatePhase::Idle {
            self.update.observe(ota_state, pages_sent, confirm_version);
        }
        if self.update.phase == UiUpdatePhase::Waiting {
            if elapsed >= self.update.recovery_remaining_ms {
                self.update.error = UiUpdateError::Unconfirmed;
                self.update.phase = UiUpdatePhase::Error;
                return effects;
            }
            self.update.recovery_remaining_ms =
                self.update.recovery_remaining_ms.saturating_sub(elapsed);
            if ota_state == OtaState::Armed && pages_sent == 0 {
                if elapsed >= u32::from(self.update.retry_after_ms) {
                    self.update.retry_after_ms = 0;
                    if self.update.restarts_left > 0 {
                        self.update.restarts_left = self.update.restarts_left.saturating_sub(1);
                        self.update.retry_after_ms = UPDATE_RESTART_BACKOFF_MS;
                        effects.enter_ota = true;
                    } else {
                        self.update.phase = UiUpdatePhase::Ready;
                        self.update.ready_remaining_ms = UPDATE_READY_TIMEOUT_MS;
                    }
                } else {
                    self.update.retry_after_ms =
                        self.update.retry_after_ms.saturating_sub(elapsed_ms);
                }
            }
        } else if self.update.phase == UiUpdatePhase::Ready
            || self.update.phase == UiUpdatePhase::Sending
        {
            if elapsed >= self.update.ready_remaining_ms {
                self.update.error = UiUpdateError::Unconfirmed;
                self.update.phase = UiUpdatePhase::Error;
            } else {
                self.update.ready_remaining_ms =
                    self.update.ready_remaining_ms.saturating_sub(elapsed);
            }
        }
        effects
    }
}
