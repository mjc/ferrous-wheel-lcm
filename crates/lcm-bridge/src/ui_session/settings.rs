//! Settings request coalescing and cache state for a UI session.

use lcm_protocol::settings::SettingsAction;

use super::{
    SessionError, SessionToken, SettingsIntent, SettingsIntentKind, SettingsRequest, UiSession,
};

#[derive(Clone, Copy)]
pub(super) struct SettingsFlow {
    active: Option<ActiveSettings>,
    preview_unsupported: bool,
    attempted: bool,
    loaded: bool,
}

#[derive(Clone, Copy)]
struct ActiveSettings {
    kind: SettingsIntentKind,
    pending: Option<SettingsIntent>,
}

impl ActiveSettings {
    const fn new(kind: SettingsIntentKind) -> Self {
        Self {
            kind,
            pending: None,
        }
    }
}

impl SettingsFlow {
    pub(super) const fn new() -> Self {
        Self {
            active: None,
            preview_unsupported: false,
            attempted: false,
            loaded: false,
        }
    }

    /// Drop work in flight. An idle cache stays usable across a lease renewal.
    pub(super) fn cancel(&mut self) -> bool {
        let was_active = self.active.is_some();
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
        update_busy: bool,
        bridge_busy: bool,
    ) -> Result<SettingsRequest, SessionError> {
        if !self.touch(token) {
            return Err(SessionError::StaleToken);
        }
        if update_busy {
            return Err(SessionError::Busy);
        }
        if intent.kind != SettingsIntentKind::Read && !self.settings.loaded {
            return Err(SessionError::NotRead);
        }
        let preview = intent.kind.is_preview();
        if self.settings.preview_unsupported && preview {
            return Ok(SettingsRequest::Ignored);
        }
        let Some(active) = &mut self.settings.active else {
            if bridge_busy {
                return Err(SessionError::SettingsBusy);
            }
            self.settings.active = Some(ActiveSettings::new(intent.kind));
            self.settings.attempted = true;
            return Ok(SettingsRequest::Start(intent.action));
        };
        if preview
            && (active.kind == SettingsIntentKind::Commit
                || active
                    .pending
                    .is_some_and(|pending| pending.kind == SettingsIntentKind::Commit))
        {
            return Ok(SettingsRequest::Ignored);
        }
        active.pending = Some(intent);
        self.settings.attempted = true;
        Ok(SettingsRequest::Queued)
    }

    pub(crate) fn settings_finished(
        &mut self,
        loaded: bool,
        preview_failed: bool,
    ) -> Option<SettingsAction> {
        let active = self.settings.active.take()?;
        self.settings.loaded = loaded;
        self.settings.preview_unsupported |= active.kind.is_preview() && preview_failed;
        let pending = active
            .pending
            .filter(|intent| !(self.settings.preview_unsupported && intent.kind.is_preview()))?;
        self.settings.active = Some(ActiveSettings::new(pending.kind));
        Some(pending.action)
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

    pub(crate) fn settings_current(&self) -> Option<SettingsIntentKind> {
        self.settings.active.map(|active| active.kind)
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
}
