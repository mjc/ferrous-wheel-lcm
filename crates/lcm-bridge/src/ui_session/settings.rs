//! Settings request coalescing and cache state for a UI session.

use super::{
    SessionError, SessionToken, SettingsIntent, SettingsIntentKind, SettingsRequest, UiSession,
};

#[derive(Clone, Copy)]
pub(super) struct SettingsFlow {
    pub(super) current: Option<SettingsIntent>,
    pub(super) pending: Option<SettingsIntent>,
    pub(super) preview_unsupported: bool,
    pub(super) attempted: bool,
    pub(super) loaded: bool,
}

impl SettingsFlow {
    pub(super) const fn new() -> Self {
        Self {
            current: None,
            pending: None,
            preview_unsupported: false,
            attempted: false,
            loaded: false,
        }
    }

    /// Drop work in flight. An idle cache stays usable across a lease renewal.
    pub(super) fn cancel(&mut self) -> bool {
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

impl UiSession {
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

    pub(crate) fn settings_current(&self) -> Option<SettingsIntent> {
        self.settings.current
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
}
