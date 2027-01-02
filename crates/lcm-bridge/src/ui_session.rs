//! Session-scoped update and settings orchestration for the bridge UI.

use lcm_protocol::settings::SettingsAction;
use vesc_protocol::wire_enum;

use crate::protocol::OtaState;

/// Covers the 3 s QML request timeout plus its one retry.
const SESSION_LEASE_MS: u32 = 10_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SessionToken(u16);

impl SessionToken {
    pub(crate) const fn from_raw(raw: u16) -> Self {
        Self(raw)
    }

    pub(crate) const fn as_u16(self) -> u16 {
        self.0
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum UiUpdatePhase {
    Idle = 0,
    Uploading = 1,
    Waiting = 2,
    Ready = 3,
    Sending = 4,
    Done = 5,
    Error = 6,
    ExternalLoading = 7,
}

/// VESC-side classification for a failed update outcome.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum UiUpdateError {
    None = 0,
    FirmwareFailed = 1,
    VersionMismatch = 2,
    Unconfirmed = 3,
    Interrupted = 4,
}

impl UiUpdateError {
    pub(crate) const fn id(self) -> u8 {
        match self {
            Self::None => 0,
            Self::FirmwareFailed => 1,
            Self::VersionMismatch => 2,
            Self::Unconfirmed => 3,
            Self::Interrupted => 4,
        }
    }
}

impl UiUpdatePhase {
    pub(crate) const fn id(self) -> u8 {
        match self {
            Self::Idle => 0,
            Self::Uploading => 1,
            Self::Waiting => 2,
            Self::Ready => 3,
            Self::Sending => 4,
            Self::Done => 5,
            Self::Error => 6,
            Self::ExternalLoading => 7,
        }
    }
}

wire_enum! {
    pub enum SettingsIntentKind {
        Read = 0,
        Preview = 1,
        ClearPreview = 2,
        Commit = 3,
    }
}

impl SettingsIntentKind {
    const fn is_preview(self) -> bool {
        match self {
            Self::Preview | Self::ClearPreview => true,
            Self::Read | Self::Commit => false,
        }
    }
}

/// A decoded settings action with its validated UI queue behavior.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SettingsIntent {
    kind: SettingsIntentKind,
    action: SettingsAction,
}

impl SettingsIntent {
    pub(crate) fn from_raw(kind: SettingsIntentKind, op: u8, value: u8) -> Option<Self> {
        let action = SettingsAction::from_raw(op, value)?;
        let action_kind = match action {
            SettingsAction::Get => SettingsIntentKind::Read,
            SettingsAction::PreviewBarEffect(Some(_)) | SettingsAction::PreviewPersonalColor(_) => {
                SettingsIntentKind::Preview
            }
            SettingsAction::PreviewBarEffect(None) => SettingsIntentKind::ClearPreview,
            SettingsAction::SetBrightness(_)
            | SettingsAction::SetBarEffect(_)
            | SettingsAction::SetDutyAlarm(_)
            | SettingsAction::SetIdleTimeout(_)
            | SettingsAction::SetLights(_)
            | SettingsAction::SetSound(_)
            | SettingsAction::SetPersonalColor(_) => SettingsIntentKind::Commit,
        };
        (kind == action_kind).then_some(Self { kind, action })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SettingsRequest {
    Start(SettingsAction),
    Queued,
    Ignored,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SessionError {
    StaleToken,
    Busy,
    NotUploading,
    NotRead,
    PageOutOfRange,
    PageOutOfOrder,
    NotReady,
    SettingsBusy,
    InvalidImage,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PageDecision {
    Accepted,
    Duplicate,
    Complete { crc16: u16 },
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SessionEffects {
    pub(crate) cancel_settings: bool,
    pub(crate) reset_update: bool,
    pub(crate) enter_ota: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OpenResult {
    pub(crate) token: SessionToken,
    pub(crate) effects: SessionEffects,
}

mod settings;
mod update;

#[cfg(test)]
use update::UPDATE_PAGE_COUNT;

/// Fixed-size controller state owned by `BridgeState`.
pub struct UiSession {
    generation: u16,
    active_token: u16,
    lease_remaining_ms: u32,
    update: update::UpdateFlow,
    settings: settings::SettingsFlow,
}

impl UiSession {
    pub(crate) const fn new() -> Self {
        Self {
            generation: 0,
            active_token: 0,
            lease_remaining_ms: 0,
            update: update::UpdateFlow::idle(),
            settings: settings::SettingsFlow::new(),
        }
    }

    pub(crate) fn open(&mut self, ota_state: OtaState, settings_busy: bool) -> OpenResult {
        let next = self.generation.wrapping_add(1);
        self.generation = if next == 0 { 1 } else { next };
        self.active_token = self.generation;
        self.lease_remaining_ms = SESSION_LEASE_MS;

        let controller_settings_busy = self.settings.cancel();
        let effects = SessionEffects {
            cancel_settings: settings_busy || controller_settings_busy,
            reset_update: self.update.reopen(ota_state),
            ..SessionEffects::default()
        };
        OpenResult {
            token: SessionToken(self.active_token),
            effects,
        }
    }

    pub(crate) fn touch(&mut self, token: SessionToken) -> bool {
        if token.0 == 0 || token.0 != self.active_token {
            return false;
        }
        self.lease_remaining_ms = SESSION_LEASE_MS;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::{
        PageDecision, SessionError, SessionToken, SettingsAction, SettingsIntent,
        SettingsIntentKind, SettingsRequest, UPDATE_PAGE_COUNT, UiSession, UiUpdateError,
        UiUpdatePhase,
    };
    use crate::protocol::OtaState;
    use lcm_protocol::update::ImageVersion;

    fn opened(ota_state: OtaState) -> (UiSession, SessionToken) {
        let mut session = UiSession::new();
        let opened = session.open(ota_state, false);
        (session, opened.token)
    }

    fn version(raw: u32) -> ImageVersion {
        ImageVersion::try_new(raw).unwrap()
    }

    fn arm_file_upload(session: &mut UiSession, token: SessionToken) {
        let crc16 = 0x9d37;
        assert_eq!(session.begin_image(token, 7, crc16, false, false), Ok(()));
        for page in 0..UPDATE_PAGE_COUNT - 1 {
            assert_eq!(session.accept_page(token, page), Ok(PageDecision::Accepted));
        }
        assert_eq!(
            session.accept_page(token, UPDATE_PAGE_COUNT - 1),
            Ok(PageDecision::Complete { crc16 })
        );
        assert_eq!(session.image_armed(token, true), Ok(()));
    }

    #[test]
    fn session_token_does_not_wrap_to_zero() {
        let mut session = UiSession::new();
        for _ in 0..=u16::MAX {
            let token = session.open(OtaState::Idle, false).token;
            assert_ne!(token.as_u16(), 0);
        }
    }

    #[test]
    fn reopened_ui_invalidates_old_intents_and_cancels_settings() {
        let (mut session, old) = opened(OtaState::Idle);
        let read = SettingsIntent::from_raw(SettingsIntentKind::Read, 0, 0).unwrap();
        assert_eq!(
            session.queue_settings(old, read, false, false),
            Ok(SettingsRequest::Start(SettingsAction::Get))
        );

        let reopened = session.open(OtaState::Idle, true);
        assert_ne!(reopened.token, old);
        assert!(reopened.effects.cancel_settings);
        assert!(!session.touch(old));
        assert!(session.touch(reopened.token));
        assert_eq!(session.settings_current(), None);
    }

    #[test]
    fn file_page_upload_is_ordered_idempotent_and_arms_at_the_end() {
        let (mut session, token) = opened(OtaState::Idle);
        let crc16 = 0x9d37;
        assert_eq!(session.begin_image(token, 7, crc16, false, false), Ok(()));
        assert_eq!(session.accept_page(token, 0), Ok(PageDecision::Accepted));
        assert_eq!(session.accept_page(token, 0), Ok(PageDecision::Duplicate));
        assert_eq!(
            session.accept_page(token, 2),
            Err(SessionError::PageOutOfOrder)
        );
        for page in 1..UPDATE_PAGE_COUNT - 1 {
            assert_eq!(session.accept_page(token, page), Ok(PageDecision::Accepted));
        }
        assert_eq!(
            session.accept_page(token, UPDATE_PAGE_COUNT - 1),
            Ok(PageDecision::Complete { crc16 })
        );
        assert_eq!(session.image_armed(token, true), Ok(()));
        assert_eq!(session.update_phase(), UiUpdatePhase::Waiting);
        assert_eq!(
            session.accept_page(token, UPDATE_PAGE_COUNT - 1),
            Ok(PageDecision::Duplicate)
        );
    }

    #[test]
    fn final_page_retry_remains_duplicate_while_sending_and_done() {
        let (mut session, token) = opened(OtaState::Idle);
        arm_file_upload(&mut session, token);
        let final_page = UPDATE_PAGE_COUNT - 1;

        session.advance(1, OtaState::Sending, 1, 0);
        assert_eq!(session.update_phase(), UiUpdatePhase::Sending);
        assert_eq!(
            session.accept_page(token, final_page),
            Ok(PageDecision::Duplicate)
        );

        session.advance(1, OtaState::Done, UPDATE_PAGE_COUNT, 7);
        assert_eq!(session.update_phase(), UiUpdatePhase::Done);
        assert_eq!(
            session.accept_page(token, final_page),
            Ok(PageDecision::Duplicate)
        );
    }

    #[test]
    fn embedded_update_clears_receipt_from_completed_file_under_same_token() {
        let (mut session, token) = opened(OtaState::Idle);
        arm_file_upload(&mut session, token);
        let final_page = UPDATE_PAGE_COUNT - 1;
        session.advance(1, OtaState::Done, UPDATE_PAGE_COUNT, 7);
        assert_eq!(session.update_phase(), UiUpdatePhase::Done);
        assert_eq!(session.upload_page(), UPDATE_PAGE_COUNT);
        assert_eq!(
            session.accept_page(token, final_page),
            Ok(PageDecision::Duplicate)
        );

        // Reuse even the same version to ensure identity comes from the upload itself.
        assert_eq!(session.embedded_armed(token, version(7)), Ok(()));
        assert_eq!(session.update_phase(), UiUpdatePhase::Waiting);
        assert_eq!(session.upload_page(), 0);
        assert_eq!(
            session.accept_page(token, 0),
            Err(SessionError::NotUploading)
        );
        assert_eq!(
            session.accept_page(token, final_page),
            Err(SessionError::NotUploading)
        );
    }

    #[test]
    fn file_receipt_survives_reopening_and_manual_recovery_of_the_same_upload() {
        let (mut session, token) = opened(OtaState::Idle);
        arm_file_upload(&mut session, token);
        let final_page = UPDATE_PAGE_COUNT - 1;
        for _ in 0..6 {
            assert!(session.touch(token));
            assert!(session.advance(1_500, OtaState::Armed, 0, 0).enter_ota);
        }
        assert!(!session.advance(1_500, OtaState::Armed, 0, 0).enter_ota);
        assert_eq!(session.update_phase(), UiUpdatePhase::Ready);

        let reopened = session.open(OtaState::Armed, false);
        assert_eq!(session.update_phase(), UiUpdatePhase::Ready);
        assert!(!reopened.effects.reset_update);
        assert_eq!(
            session.accept_page(token, final_page),
            Err(SessionError::StaleToken)
        );
        assert_eq!(
            session.accept_page(reopened.token, final_page),
            Ok(PageDecision::Duplicate)
        );
        assert_eq!(session.retry_recovery(reopened.token), Ok(()));
        assert_eq!(session.update_phase(), UiUpdatePhase::Waiting);
        assert_eq!(session.target_version(), 7);
        assert_eq!(
            session.accept_page(reopened.token, final_page),
            Ok(PageDecision::Duplicate)
        );
    }

    #[test]
    fn final_page_retry_after_error_keeps_token_and_upload_identity_checks() {
        let (mut session, token) = opened(OtaState::Idle);
        arm_file_upload(&mut session, token);
        let final_page = UPDATE_PAGE_COUNT - 1;
        session.advance(1, OtaState::Error, 0, 0);
        assert_eq!(session.update_phase(), UiUpdatePhase::Error);
        assert_eq!(
            session.accept_page(token, final_page),
            Ok(PageDecision::Duplicate)
        );

        let reopened = session.open(OtaState::Error, false);
        assert_eq!(
            session.accept_page(token, final_page),
            Err(SessionError::StaleToken)
        );
        assert_eq!(session.update_phase(), UiUpdatePhase::Idle);
        assert_eq!(
            session.begin_image(reopened.token, 8, 0x2718, false, false),
            Ok(())
        );
        assert_eq!(
            session.accept_page(reopened.token, final_page),
            Err(SessionError::PageOutOfOrder)
        );
    }

    #[test]
    fn rejected_final_page_does_not_create_a_retry_receipt() {
        let (mut session, token) = opened(OtaState::Idle);
        assert_eq!(session.begin_image(token, 7, 0x9d37, false, false), Ok(()));
        for page in 0..UPDATE_PAGE_COUNT - 1 {
            assert_eq!(session.accept_page(token, page), Ok(PageDecision::Accepted));
        }
        let final_page = UPDATE_PAGE_COUNT - 1;
        assert!(matches!(
            session.accept_page(token, final_page),
            Ok(PageDecision::Complete { .. })
        ));
        assert_eq!(session.image_armed(token, false), Ok(()));
        assert_eq!(session.update_phase(), UiUpdatePhase::Error);
        assert_eq!(
            session.accept_page(token, final_page),
            Err(SessionError::NotUploading)
        );
    }

    #[test]
    fn lost_page_reply_can_be_retried_after_the_qml_request_timeout() {
        let (mut session, token) = opened(OtaState::Idle);
        assert_eq!(session.begin_image(token, 7, 0x9d37, false, false), Ok(()));
        assert_eq!(session.accept_page(token, 0), Ok(PageDecision::Accepted));

        // The bridge accepted page 0, but the 3-second QML request timeout
        // loses its reply. QML resends that page with the same live token.
        session.advance(3_000, OtaState::Loading, 0, 0);
        assert_eq!(session.accept_page(token, 0), Ok(PageDecision::Duplicate));
        assert_eq!(session.update_phase(), UiUpdatePhase::Uploading);
    }

    #[test]
    fn reopening_during_partial_upload_resets_it_but_preserves_armed_work() {
        let (mut session, old) = opened(OtaState::Idle);
        assert_eq!(session.begin_image(old, 7, 1, false, false), Ok(()));
        assert_eq!(session.accept_page(old, 0), Ok(PageDecision::Accepted));

        let reopened = session.open(OtaState::Loading, false);
        assert!(reopened.effects.reset_update);
        assert_eq!(session.update_phase(), UiUpdatePhase::Idle);
        assert_eq!(
            session.begin_image(old, 7, 1, false, false),
            Err(SessionError::StaleToken)
        );

        assert_eq!(session.embedded_armed(reopened.token, version(9)), Ok(()));
        let next = session.open(OtaState::Armed, false);
        assert!(!next.effects.reset_update);
        assert_eq!(session.update_phase(), UiUpdatePhase::Waiting);
        assert!(!session.touch(reopened.token));
    }

    #[test]
    fn recovery_retries_are_bounded_and_spaced_by_the_backoff() {
        let (mut session, token) = opened(OtaState::Idle);
        assert_eq!(session.embedded_armed(token, version(9)), Ok(()));
        let mut requests = 0_u8;
        for attempt in 0..6 {
            assert!(session.touch(token));
            if session.advance(1, OtaState::Armed, 0, 0).enter_ota {
                requests += 1;
            }
            if attempt < 5 {
                assert!(!session.advance(1_499, OtaState::Armed, 0, 0).enter_ota);
                assert!(session.touch(token));
            }
        }
        assert_eq!(requests, 6);
        assert!(!session.advance(1_500, OtaState::Armed, 0, 0).enter_ota);
        assert_eq!(session.update_phase(), UiUpdatePhase::Ready);
        assert!(session.touch(token));
        assert_eq!(session.retry_recovery(token), Ok(()));
        assert!(session.advance(1, OtaState::Armed, 0, 0).enter_ota);
    }

    #[test]
    fn completion_requires_matching_version_and_all_pages() {
        let (mut session, token) = opened(OtaState::Idle);
        assert_eq!(session.embedded_armed(token, version(9)), Ok(()));
        session.advance(1, OtaState::Done, UPDATE_PAGE_COUNT - 1, 9);
        assert_eq!(session.update_phase(), UiUpdatePhase::Error);
        assert_eq!(session.update_error(), UiUpdateError::VersionMismatch);

        assert_eq!(session.embedded_armed(token, version(9)), Ok(()));
        session.advance(1, OtaState::Done, UPDATE_PAGE_COUNT, 8);
        assert_eq!(session.update_phase(), UiUpdatePhase::Error);
        assert_eq!(session.update_error(), UiUpdateError::VersionMismatch);

        assert_eq!(session.embedded_armed(token, version(9)), Ok(()));
        session.advance(1, OtaState::Done, UPDATE_PAGE_COUNT, 9);
        assert_eq!(session.update_phase(), UiUpdatePhase::Done);
        assert_eq!(session.update_error(), UiUpdateError::None);
    }

    #[test]
    fn reopened_ui_adopts_armed_and_sending_updates_without_restarting_them() {
        let (mut session, token) = opened(OtaState::Armed);
        assert_eq!(session.update_phase(), UiUpdatePhase::Ready);
        assert!(session.watching_existing());
        assert!(!session.advance(20, OtaState::Armed, 0, 0).enter_ota);

        let reopened = session.open(OtaState::Armed, false);
        assert_ne!(reopened.token, token);
        assert_eq!(session.update_phase(), UiUpdatePhase::Ready);
        assert!(!reopened.effects.reset_update);

        session.advance(20, OtaState::Sending, 1, 0);
        assert_eq!(session.update_phase(), UiUpdatePhase::Sending);
        let next = session.open(OtaState::Sending, false);
        assert!(!next.effects.reset_update);
        assert_eq!(session.update_phase(), UiUpdatePhase::Sending);
    }

    #[test]
    fn reopening_preserves_recovery_backoff_and_monitoring_deadlines() {
        let (mut waiting, token) = opened(OtaState::Idle);
        assert_eq!(waiting.embedded_armed(token, version(9)), Ok(()));
        assert!(waiting.advance(1, OtaState::Armed, 0, 0).enter_ota);
        assert!(!waiting.advance(1_000, OtaState::Armed, 0, 0).enter_ota);
        assert!(!waiting.open(OtaState::Armed, false).effects.reset_update);
        assert_eq!(waiting.update_phase(), UiUpdatePhase::Waiting);
        assert!(!waiting.advance(499, OtaState::Armed, 0, 0).enter_ota);
        assert!(waiting.advance(1, OtaState::Armed, 0, 0).enter_ota);

        for (ota, phase) in [
            (OtaState::Armed, UiUpdatePhase::Ready),
            (OtaState::Sending, UiUpdatePhase::Sending),
        ] {
            let (mut session, token) = opened(ota);
            assert_eq!(session.update_phase(), phase);
            session.advance(60_000, ota, 0, 0);
            let reopened = session.open(ota, false);
            assert!(!reopened.effects.reset_update);
            assert_eq!(session.update_phase(), phase);
            assert!(!session.touch(token));
            session.advance(59_999, ota, 0, 0);
            assert_eq!(session.update_phase(), phase);
            session.advance(1, ota, 0, 0);
            assert_eq!(session.update_phase(), UiUpdatePhase::Error);
            assert_eq!(session.update_error(), UiUpdateError::Unconfirmed);
        }
    }

    #[test]
    fn new_ui_session_suppresses_terminal_results_but_adopts_active_updates() {
        let (mut session, token) = opened(OtaState::Idle);
        assert_eq!(session.embedded_armed(token, version(9)), Ok(()));
        session.advance(1, OtaState::Done, UPDATE_PAGE_COUNT, 9);
        assert_eq!(session.update_phase(), UiUpdatePhase::Done);

        let reopened = session.open(OtaState::Done, false);
        assert_eq!(session.update_phase(), UiUpdatePhase::Idle);
        assert_eq!(session.update_error(), UiUpdateError::None);
        assert!(!reopened.effects.reset_update);

        let active = session.open(OtaState::Armed, false);
        assert_eq!(session.update_phase(), UiUpdatePhase::Ready);
        assert!(session.watching_existing());
        assert!(!active.effects.reset_update);

        let (mut failed, _) = opened(OtaState::Loading);
        assert_eq!(failed.update_phase(), UiUpdatePhase::ExternalLoading);
        failed.advance(1, OtaState::Error, 0, 0);
        assert_eq!(failed.update_phase(), UiUpdatePhase::Error);
        assert_eq!(failed.update_error(), UiUpdateError::FirmwareFailed);
        let reopened = failed.open(OtaState::Idle, false);
        assert_eq!(failed.update_phase(), UiUpdatePhase::Idle);
        assert_eq!(failed.update_error(), UiUpdateError::None);
        assert!(!reopened.effects.reset_update);
    }

    #[test]
    fn reopening_preserves_external_loading_until_the_other_client_arms() {
        let (mut session, token) = opened(OtaState::Idle);
        let idle = session.open(OtaState::Idle, false);
        assert_eq!(session.update_phase(), UiUpdatePhase::Idle);
        assert!(!idle.effects.reset_update);
        assert!(!session.touch(token));

        session.advance(20, OtaState::Loading, 0, 0);
        assert_eq!(session.update_phase(), UiUpdatePhase::ExternalLoading);
        let reopened = session.open(OtaState::Loading, false);
        assert_eq!(session.update_phase(), UiUpdatePhase::ExternalLoading);
        assert!(!reopened.effects.reset_update);
        assert!(!session.touch(idle.token));

        session.advance(20, OtaState::Armed, 0, 0);
        assert_eq!(session.update_phase(), UiUpdatePhase::Ready);
        assert!(session.watching_existing());
        assert_eq!(session.target_version(), 0);
        assert_eq!(session.upload_page(), 0);
    }

    #[test]
    fn adopted_update_can_be_restarted_and_confirmed_without_known_version() {
        let (mut session, token) = opened(OtaState::Armed);
        assert!(session.watching_existing());
        assert_eq!(session.target_version(), 0);
        assert_eq!(session.retry_recovery(token), Ok(()));
        assert!(session.watching_existing());
        assert_eq!(session.target_version(), 0);
        session.advance(1, OtaState::Sending, 1, 0);
        session.advance(1, OtaState::Done, UPDATE_PAGE_COUNT, 42);
        assert_eq!(session.update_phase(), UiUpdatePhase::Done);
        assert_eq!(session.update_error(), UiUpdateError::None);
        assert!(session.watching_existing());
    }

    #[test]
    fn cancelled_read_remains_attempted_and_unloaded() {
        let (mut session, token) = opened(OtaState::Idle);
        let read = SettingsIntent::from_raw(SettingsIntentKind::Read, 0, 0).unwrap();
        assert_eq!(
            session.queue_settings(token, read, false, false),
            Ok(SettingsRequest::Start(SettingsAction::Get))
        );
        assert_eq!(session.settings_finished(true, false), None);
        assert_eq!(
            session.queue_settings(token, read, false, false),
            Ok(SettingsRequest::Start(SettingsAction::Get))
        );
        assert_eq!(session.cancel_settings(token), Ok(true));
        assert!(session.settings_attempted());
        assert!(!session.settings_loaded());
        assert_eq!(session.settings_current(), None);
    }

    #[test]
    fn reopening_idle_settings_preserves_loaded_state() {
        let (mut session, token) = opened(OtaState::Idle);
        let read = SettingsIntent::from_raw(SettingsIntentKind::Read, 0, 0).unwrap();
        assert_eq!(
            session.queue_settings(token, read, false, false),
            Ok(SettingsRequest::Start(SettingsAction::Get))
        );
        assert_eq!(session.settings_finished(true, false), None);
        let reopened = session.open(OtaState::Idle, false);
        assert!(!reopened.effects.cancel_settings);
        assert!(session.settings_loaded());
    }

    #[test]
    fn idle_session_ignores_old_terminal_update_states() {
        for old in [OtaState::Done, OtaState::Error] {
            let (mut session, _) = opened(OtaState::Idle);
            session.advance(1, old, UPDATE_PAGE_COUNT, 42);
            assert_eq!(session.update_phase(), UiUpdatePhase::Idle);
        }
    }

    #[test]
    fn update_monitoring_deadlines_fail_closed() {
        let (mut waiting, token) = opened(OtaState::Idle);
        assert_eq!(waiting.embedded_armed(token, version(9)), Ok(()));
        let effects = waiting.advance(45_000, OtaState::Armed, 0, 0);
        assert!(!effects.enter_ota);
        assert_eq!(waiting.update_phase(), UiUpdatePhase::Error);
        assert_eq!(waiting.update_error(), UiUpdateError::Unconfirmed);

        let (mut ready, _) = opened(OtaState::Armed);
        ready.advance(60_000, OtaState::Armed, 0, 0);
        ready.advance(60_000, OtaState::Armed, 0, 0);
        assert_eq!(ready.update_phase(), UiUpdatePhase::Error);
        assert_eq!(ready.update_error(), UiUpdateError::Unconfirmed);

        let (mut sending, _) = opened(OtaState::Sending);
        sending.advance(60_000, OtaState::Sending, 1, 0);
        sending.advance(60_000, OtaState::Sending, 1, 0);
        assert_eq!(sending.update_phase(), UiUpdatePhase::Error);
        assert_eq!(sending.update_error(), UiUpdateError::Unconfirmed);
    }

    #[test]
    fn settings_coalesce_preview_and_preserve_a_pending_commit() {
        let (mut session, token) = opened(OtaState::Idle);
        let read = SettingsIntent::from_raw(SettingsIntentKind::Read, 0, 0).unwrap();
        let effect = SettingsIntent::from_raw(SettingsIntentKind::Preview, 2, 0x84).unwrap();
        let hue = SettingsIntent::from_raw(SettingsIntentKind::Preview, 8, 120).unwrap();
        let commit = SettingsIntent::from_raw(SettingsIntentKind::Commit, 2, 4).unwrap();
        assert_eq!(
            session.queue_settings(token, effect, false, false),
            Err(SessionError::NotRead)
        );
        assert_eq!(
            session.queue_settings(token, read, false, false),
            Ok(SettingsRequest::Start(SettingsAction::Get))
        );
        assert_eq!(session.settings_finished(true, false), None);
        assert_eq!(
            session.queue_settings(token, read, false, false),
            Ok(SettingsRequest::Start(SettingsAction::Get))
        );
        assert_eq!(
            session.queue_settings(token, effect, false, true),
            Ok(SettingsRequest::Queued)
        );
        assert_eq!(
            session.queue_settings(token, hue, false, true),
            Ok(SettingsRequest::Queued)
        );
        assert_eq!(session.settings_current(), Some(SettingsIntentKind::Read));
        assert_eq!(
            session.settings_finished(true, false),
            Some(SettingsAction::PreviewPersonalColor(120))
        );
        assert_eq!(
            session.queue_settings(token, commit, false, true),
            Ok(SettingsRequest::Queued)
        );
        assert_eq!(
            session.queue_settings(token, effect, false, true),
            Ok(SettingsRequest::Ignored)
        );
        assert_eq!(
            session.settings_finished(true, false),
            Some(SettingsAction::SetBarEffect(4))
        );
        assert_eq!(session.settings_current(), Some(SettingsIntentKind::Commit));
        assert_eq!(
            session.queue_settings(token, effect, false, true),
            Ok(SettingsRequest::Ignored)
        );
        assert_eq!(session.settings_finished(true, false), None);
    }

    #[test]
    fn session_expiry_cancels_settings_and_partial_upload() {
        let (mut session, token) = opened(OtaState::Idle);
        let read = SettingsIntent::from_raw(SettingsIntentKind::Read, 0, 0).unwrap();
        assert_eq!(
            session.queue_settings(token, read, false, false),
            Ok(SettingsRequest::Start(SettingsAction::Get))
        );
        assert_eq!(
            session.begin_image(token, 7, 1, false, true),
            Err(SessionError::Busy)
        );
        let effects = session.advance(10_000, OtaState::Idle, 0, 0);
        assert!(effects.cancel_settings);
        assert!(!session.touch(token));

        let reopened = session.open(OtaState::Idle, false);
        assert_eq!(
            session.begin_image(reopened.token, 7, 1, false, false),
            Ok(())
        );
        let effects = session.advance(10_000, OtaState::Loading, 0, 0);
        assert!(effects.reset_update);
        assert_eq!(session.update_phase(), UiUpdatePhase::Idle);
    }
}
