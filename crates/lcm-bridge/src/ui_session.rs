//! Session-scoped update and settings orchestration for the bridge UI.

use crate::protocol::OtaState;

/// Covers the 3 s QML request timeout plus its one retry.
const SESSION_LEASE_MS: u32 = 10_000;
const UPDATE_RECOVERY_TIMEOUT_MS: u32 = 45_000;
const UPDATE_READY_TIMEOUT_MS: u32 = 120_000;
const UPDATE_RESTART_BACKOFF_MS: u16 = 1_500;
const MAX_AUTOMATIC_RESTARTS: u8 = 6;
const MAX_MANUAL_RESTARTS: u8 = 6;
const UPDATE_PAGE_COUNT: u8 = lcm_protocol::update::APP_PAGES_U8;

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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SettingsIntentKind {
    Read,
    Preview,
    ClearPreview,
    Commit,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SettingsIntent {
    pub(crate) kind: SettingsIntentKind,
    pub(crate) op: u8,
    pub(crate) value: u8,
}

impl SettingsIntent {
    pub(crate) const fn new(kind: SettingsIntentKind, op: u8, value: u8) -> Self {
        Self { kind, op, value }
    }

    const fn is_preview(self) -> bool {
        matches!(
            self.kind,
            SettingsIntentKind::Preview | SettingsIntentKind::ClearPreview
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SettingsRequest {
    Start(SettingsIntent),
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
    InvalidIntent,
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

#[derive(Clone, Copy)]
struct UpdateFlow {
    phase: UiUpdatePhase,
    target_version: u32,
    expected_crc16: u16,
    next_page: u8,
    restarts_left: u8,
    retry_after_ms: u16,
    recovery_remaining_ms: u32,
    ready_remaining_ms: u32,
    watching_existing: bool,
}

impl UpdateFlow {
    const fn idle() -> Self {
        Self {
            phase: UiUpdatePhase::Idle,
            target_version: 0,
            expected_crc16: 0,
            next_page: 0,
            restarts_left: 0,
            retry_after_ms: 0,
            recovery_remaining_ms: 0,
            ready_remaining_ms: 0,
            watching_existing: false,
        }
    }

    fn begin_waiting(&mut self, target_version: u32, crc16: u16, restarts: u8) {
        self.phase = UiUpdatePhase::Waiting;
        self.target_version = target_version;
        self.expected_crc16 = crc16;
        self.restarts_left = restarts;
        self.retry_after_ms = 0;
        self.recovery_remaining_ms = UPDATE_RECOVERY_TIMEOUT_MS;
        self.ready_remaining_ms = 0;
        self.watching_existing = false;
    }

    fn adopt(&mut self, ota_state: OtaState) {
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
            UiUpdatePhase::Uploading | UiUpdatePhase::Done | UiUpdatePhase::Error => {}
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
                            UiUpdatePhase::Error
                        };
                    }
                    OtaState::Error | OtaState::Idle | OtaState::Loading => {
                        self.phase = UiUpdatePhase::Error;
                    }
                    OtaState::Armed => {
                        if self.phase == UiUpdatePhase::Sending {
                            self.phase = UiUpdatePhase::Error;
                        }
                    }
                }
            }
        }
    }
}

#[derive(Clone, Copy)]
struct SettingsFlow {
    current: Option<SettingsIntent>,
    pending: Option<SettingsIntent>,
    preview_unsupported: bool,
    attempted: bool,
    loaded: bool,
}

impl SettingsFlow {
    const fn new() -> Self {
        Self {
            current: None,
            pending: None,
            preview_unsupported: false,
            attempted: false,
            loaded: false,
        }
    }

    /// Drop work in flight. An idle cache stays usable across a lease renewal.
    fn cancel(&mut self) -> bool {
        let was_active = self.current.is_some() || self.pending.is_some();
        if was_active {
            *self = Self {
                preview_unsupported: self.preview_unsupported,
                ..Self::new()
            };
        }
        was_active
    }
}

/// Fixed-size controller state owned by `BridgeState`.
pub struct UiSession {
    generation: u16,
    active_token: u16,
    lease_remaining_ms: u32,
    update: UpdateFlow,
    settings: SettingsFlow,
}

impl UiSession {
    pub(crate) const fn new() -> Self {
        Self {
            generation: 0,
            active_token: 0,
            lease_remaining_ms: 0,
            update: UpdateFlow::idle(),
            settings: SettingsFlow::new(),
        }
    }

    pub(crate) fn open(&mut self, ota_state: OtaState, settings_busy: bool) -> OpenResult {
        let next = self.generation.wrapping_add(1);
        self.generation = if next == 0 { 1 } else { next };
        self.active_token = self.generation;
        self.lease_remaining_ms = SESSION_LEASE_MS;

        let controller_settings_busy = self.settings.cancel();
        let mut effects = SessionEffects {
            cancel_settings: settings_busy || controller_settings_busy,
            ..SessionEffects::default()
        };
        if self.update.phase == UiUpdatePhase::Uploading {
            self.update = UpdateFlow::idle();
            effects.reset_update = true;
        } else if self.update.phase == UiUpdatePhase::Idle
            || (self.update.phase == UiUpdatePhase::Error && ota_state.is_active())
        {
            self.update.adopt(ota_state);
        }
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
        if self.update.phase == UiUpdatePhase::Waiting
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
            self.update.begin_waiting(
                self.update.target_version,
                self.update.expected_crc16,
                MAX_AUTOMATIC_RESTARTS,
            );
        } else {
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

    pub(crate) fn queue_settings(
        &mut self,
        token: SessionToken,
        intent: SettingsIntent,
        bridge_busy: bool,
    ) -> Result<SettingsRequest, SessionError> {
        if !self.touch(token) {
            return Err(SessionError::StaleToken);
        }
        if self.settings.preview_unsupported && intent.is_preview() {
            return Ok(SettingsRequest::Ignored);
        }
        if self.settings.current.is_none() && !bridge_busy {
            self.settings.current = Some(intent);
            self.settings.attempted = true;
            return Ok(SettingsRequest::Start(intent));
        }
        if self.settings.current.is_none() {
            return Err(SessionError::SettingsBusy);
        }
        if self
            .settings
            .pending
            .is_some_and(|pending| pending.kind == SettingsIntentKind::Commit)
            && intent.is_preview()
        {
            return Ok(SettingsRequest::Ignored);
        }
        if self
            .settings
            .current
            .is_some_and(|current| current.kind == SettingsIntentKind::Commit)
            && intent.is_preview()
        {
            return Ok(SettingsRequest::Ignored);
        }
        self.settings.pending = Some(intent);
        self.settings.attempted = true;
        Ok(SettingsRequest::Queued)
    }

    pub(crate) fn settings_finished(
        &mut self,
        preview_unsupported: bool,
    ) -> Option<SettingsIntent> {
        self.settings.current = None;
        self.settings.preview_unsupported |= preview_unsupported;
        if self.settings.preview_unsupported
            && self
                .settings
                .pending
                .is_some_and(SettingsIntent::is_preview)
        {
            self.settings.pending = None;
        }
        let pending = self.settings.pending.take()?;
        self.settings.current = Some(pending);
        Some(pending)
    }

    pub(crate) fn cancel_settings(&mut self, token: SessionToken) -> Result<bool, SessionError> {
        if !self.touch(token) {
            return Err(SessionError::StaleToken);
        }
        let was_active = self.settings.cancel();
        // A cancelled read must not restart by itself.
        self.settings.attempted = true;
        self.settings.loaded = false;
        Ok(was_active)
    }

    pub(crate) fn invalidate_settings(&mut self) {
        self.settings = SettingsFlow::new();
    }

    pub(crate) fn update_phase(&self) -> UiUpdatePhase {
        self.update.phase
    }

    pub(crate) fn settings_current(&self) -> Option<SettingsIntent> {
        self.settings.current
    }

    pub(crate) const fn target_version(&self) -> u32 {
        self.update.target_version
    }

    pub(crate) const fn watching_existing(&self) -> bool {
        self.update.watching_existing
    }

    pub(crate) const fn preview_unsupported(&self) -> bool {
        self.settings.preview_unsupported
    }

    pub(crate) const fn settings_attempted(&self) -> bool {
        self.settings.attempted
    }

    pub(crate) const fn settings_loaded(&self) -> bool {
        self.settings.loaded
    }

    pub(crate) fn set_settings_loaded(&mut self, loaded: bool) {
        self.settings.loaded = loaded;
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
        self.update.phase = UiUpdatePhase::Error;
        Ok(())
    }

    pub(crate) fn fail_update(&mut self, token: SessionToken) -> Result<(), SessionError> {
        if !self.touch(token) {
            return Err(SessionError::StaleToken);
        }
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
                self.update.phase = UiUpdatePhase::Error;
            } else {
                self.update.ready_remaining_ms =
                    self.update.ready_remaining_ms.saturating_sub(elapsed);
            }
        }
        effects
    }
}

#[cfg(test)]
mod tests {
    use super::{
        PageDecision, SessionError, SessionToken, SettingsIntent, SettingsIntentKind,
        SettingsRequest, UPDATE_PAGE_COUNT, UiSession, UiUpdatePhase,
    };
    use crate::protocol::OtaState;

    fn opened(ota_state: OtaState) -> (UiSession, SessionToken) {
        let mut session = UiSession::new();
        let opened = session.open(ota_state, false);
        (session, opened.token)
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
        let read = SettingsIntent::new(SettingsIntentKind::Read, 0, 0);
        assert_eq!(
            session.queue_settings(old, read, false),
            Ok(SettingsRequest::Start(read))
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

        assert_eq!(
            session.embedded_armed(reopened.token, 9, false, false),
            Ok(())
        );
        let next = session.open(OtaState::Armed, false);
        assert!(!next.effects.reset_update);
        assert_eq!(session.update_phase(), UiUpdatePhase::Waiting);
        assert!(!session.touch(reopened.token));
    }

    #[test]
    fn recovery_retries_are_bounded_and_spaced_by_the_backoff() {
        let (mut session, token) = opened(OtaState::Idle);
        assert_eq!(session.embedded_armed(token, 9, false, false), Ok(()));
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
        assert_eq!(session.embedded_armed(token, 9, false, false), Ok(()));
        session.advance(1, OtaState::Done, UPDATE_PAGE_COUNT - 1, 9);
        assert_eq!(session.update_phase(), UiUpdatePhase::Error);

        assert_eq!(session.embedded_armed(token, 9, false, false), Ok(()));
        session.advance(1, OtaState::Done, UPDATE_PAGE_COUNT, 8);
        assert_eq!(session.update_phase(), UiUpdatePhase::Error);

        assert_eq!(session.embedded_armed(token, 9, false, false), Ok(()));
        session.advance(1, OtaState::Done, UPDATE_PAGE_COUNT, 9);
        assert_eq!(session.update_phase(), UiUpdatePhase::Done);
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
    fn adopted_update_can_be_restarted_and_confirmed_without_known_version() {
        let (mut session, token) = opened(OtaState::Armed);
        assert_eq!(session.retry_recovery(token), Ok(()));
        session.advance(1, OtaState::Sending, 1, 0);
        session.advance(1, OtaState::Done, UPDATE_PAGE_COUNT, 42);
        assert_eq!(session.update_phase(), UiUpdatePhase::Done);
    }

    #[test]
    fn cancelled_read_remains_attempted_and_unloaded() {
        let (mut session, token) = opened(OtaState::Idle);
        let read = SettingsIntent::new(SettingsIntentKind::Read, 0, 0);
        session.set_settings_loaded(true);
        assert_eq!(
            session.queue_settings(token, read, false),
            Ok(SettingsRequest::Start(read))
        );
        assert_eq!(session.cancel_settings(token), Ok(true));
        assert!(session.settings_attempted());
        assert!(!session.settings_loaded());
        assert_eq!(session.settings_current(), None);
    }

    #[test]
    fn reopening_idle_settings_preserves_loaded_state() {
        let (mut session, _) = opened(OtaState::Idle);
        session.set_settings_loaded(true);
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
        assert_eq!(waiting.embedded_armed(token, 9, false, false), Ok(()));
        let effects = waiting.advance(45_000, OtaState::Armed, 0, 0);
        assert!(!effects.enter_ota);
        assert_eq!(waiting.update_phase(), UiUpdatePhase::Error);

        let (mut ready, _) = opened(OtaState::Armed);
        ready.advance(60_000, OtaState::Armed, 0, 0);
        ready.advance(60_000, OtaState::Armed, 0, 0);
        assert_eq!(ready.update_phase(), UiUpdatePhase::Error);

        let (mut sending, _) = opened(OtaState::Sending);
        sending.advance(60_000, OtaState::Sending, 1, 0);
        sending.advance(60_000, OtaState::Sending, 1, 0);
        assert_eq!(sending.update_phase(), UiUpdatePhase::Error);
    }

    #[test]
    fn settings_coalesce_preview_and_preserve_a_pending_commit() {
        let (mut session, token) = opened(OtaState::Idle);
        let read = SettingsIntent::new(SettingsIntentKind::Read, 0, 0);
        let effect = SettingsIntent::new(SettingsIntentKind::Preview, 2, 0x84);
        let hue = SettingsIntent::new(SettingsIntentKind::Preview, 8, 120);
        let commit = SettingsIntent::new(SettingsIntentKind::Commit, 2, 4);
        assert_eq!(
            session.queue_settings(token, read, false),
            Ok(SettingsRequest::Start(read))
        );
        assert_eq!(
            session.queue_settings(token, effect, true),
            Ok(SettingsRequest::Queued)
        );
        assert_eq!(
            session.queue_settings(token, hue, true),
            Ok(SettingsRequest::Queued)
        );
        assert_eq!(
            session.queue_settings(token, commit, true),
            Ok(SettingsRequest::Queued)
        );
        assert_eq!(
            session.queue_settings(token, effect, true),
            Ok(SettingsRequest::Ignored)
        );
        assert_eq!(session.settings_finished(false), Some(commit));
        assert_eq!(session.settings_finished(false), None);
    }

    #[test]
    fn session_expiry_cancels_settings_and_partial_upload() {
        let (mut session, token) = opened(OtaState::Idle);
        let read = SettingsIntent::new(SettingsIntentKind::Read, 0, 0);
        assert_eq!(
            session.queue_settings(token, read, false),
            Ok(SettingsRequest::Start(read))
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
