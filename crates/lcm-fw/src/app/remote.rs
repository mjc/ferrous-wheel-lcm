//! Remote settings requests, guarded edits and readback for the Update Bridge.

use super::{App, Platform, Reading};
use lcm_core::{
    anim::Effect,
    prefs::{AnimSlot, DutyAlertThreshold, HeadlightPreset},
};
use lcm_protocol::settings::{
    self, GUARD_CAN_WRITE, GUARD_MENU_ACTIVE, GUARD_PREFS_SAVED, GUARD_TELEMETRY_FRESH,
    SettingsAction, SettingsRequest, SettingsSnapshot, SettingsStatus,
};

enum SettingsActionOutcome {
    Immediate(SettingsStatus),
    Saved(bool),
}

impl SettingsActionOutcome {
    fn finish(self, mut guard_flags: u8) -> (SettingsStatus, u8) {
        match self {
            Self::Immediate(status) => (status, guard_flags),
            Self::Saved(true) => {
                guard_flags |= GUARD_PREFS_SAVED;
                (SettingsStatus::Ok, guard_flags)
            }
            Self::Saved(false) => {
                guard_flags &= !GUARD_PREFS_SAVED;
                (SettingsStatus::SaveFailed, guard_flags)
            }
        }
    }
}

/// Queued remote settings response capturing the authoritative guard byte
/// computed when the request was handled.
#[derive(Clone, Copy)]
pub(super) struct PendingSettings {
    seq: u8,
    status: SettingsStatus,
    guard_flags: u8,
}

impl Reading<'_> {
    fn settings_guard_flags(&self) -> u8 {
        let mut flags = GUARD_TELEMETRY_FRESH;
        if self.control_pads().is_some() {
            flags |= settings::GUARD_STATIONARY;
        }
        if self.locked() {
            flags |= settings::GUARD_LOCKED;
        }
        if self.fault() {
            flags |= settings::GUARD_FAULT_ACTIVE;
        }
        if !self.pads().is_clear() {
            flags |= settings::GUARD_PADS_ACTIVE;
        }
        flags
    }
}

impl App {
    /// Encode a queued remote settings response, clearing the pending slot and
    /// preparing for the bridge's selective VESC telemetry reply.
    pub fn take_settings_reply_into(
        &mut self,
        out: &mut [u8; settings::RESPONSE_FRAME_LEN],
    ) -> bool {
        let Some(pending) = self.pending_settings.take() else {
            return false;
        };
        let snapshot = self.settings_snapshot(pending.guard_flags);
        settings::encode_response_fields_into(pending.seq, pending.status, &snapshot, out);
        self.telemetry.prepare_settings_reply_poll();
        true
    }

    pub(super) fn queue_invalid_settings_reply(&mut self, seq: u8) {
        let (guard_flags, _) = self.settings_write_gate();
        self.pending_settings = Some(PendingSettings {
            seq,
            status: SettingsStatus::InvalidValue,
            guard_flags,
        });
    }

    fn settings_write_gate(&self) -> (u8, Option<SettingsStatus>) {
        let mut flags = match self.telemetry.live() {
            Some(reading) => reading.settings_guard_flags(),
            None if self.telemetry.comm_timeout_fault() => settings::GUARD_FAULT_ACTIVE,
            None => 0,
        };
        if self.menu.is_active() {
            flags |= GUARD_MENU_ACTIVE;
        }
        if !self.store.is_dirty() {
            flags |= GUARD_PREFS_SAVED;
        }
        let denial = if flags & GUARD_TELEMETRY_FRESH == 0 {
            Some(SettingsStatus::StaleTelemetry)
        } else if flags & settings::GUARD_LOCKED != 0 {
            Some(SettingsStatus::Locked)
        } else if flags & settings::GUARD_FAULT_ACTIVE != 0 {
            Some(SettingsStatus::FaultActive)
        } else if flags & settings::GUARD_STATIONARY == 0 {
            Some(SettingsStatus::NotStationary)
        } else if flags & settings::GUARD_PADS_ACTIVE != 0 {
            Some(SettingsStatus::PadsActive)
        } else if flags & settings::GUARD_MENU_ACTIVE != 0 {
            Some(SettingsStatus::MenuActive)
        } else {
            flags |= GUARD_CAN_WRITE;
            None
        };
        (flags, denial)
    }

    fn settings_snapshot(&self, guard_flags: u8) -> SettingsSnapshot {
        let prefs = &self.store.prefs;
        SettingsSnapshot::from_trusted_parts(settings::SettingsSnapshotFields {
            guard_flags,
            pref_flags: prefs.settings_bits(),
            headlight_preset: prefs.headlight_preset.id(),
            headlight_brightness: prefs.headlight_brightness.get(),
            idle_effect: prefs.animation(AnimSlot::Idle).id(),
            ride_effect: prefs.animation(AnimSlot::Ride).id(),
            duty_alert_pct: prefs.duty_alert_pct.get(),
            personal_color_hue: prefs.personal_color_hue,
        })
    }

    #[inline(always)]
    pub(super) fn handle_settings_request<P: Platform>(
        &mut self,
        req: SettingsRequest,
        platform: &mut P,
    ) {
        let (guard_flags, denial) = self.settings_write_gate();
        let (status, guard_flags) = self
            .apply_settings_action(req.action, denial, platform)
            .finish(guard_flags);
        self.pending_settings = Some(PendingSettings {
            seq: req.seq,
            status,
            guard_flags,
        });
    }

    #[inline(always)]
    fn apply_settings_action<P: Platform>(
        &mut self,
        action: SettingsAction,
        denial: Option<SettingsStatus>,
        platform: &mut P,
    ) -> SettingsActionOutcome {
        let p = &mut self.store.prefs;
        let changed = match (action, denial) {
            (SettingsAction::Get, _) => {
                return SettingsActionOutcome::Immediate(SettingsStatus::Ok);
            }
            (_, Some(status)) => {
                self.lighting.clear_previews();
                return SettingsActionOutcome::Immediate(status);
            }
            (SettingsAction::PreviewBarEffect(opt), None) => {
                match opt.and_then(Effect::from_wire_id) {
                    Some(effect) => self.lighting.set_preview_effect(Some(effect)),
                    None => self.lighting.clear_previews(),
                }
                None
            }
            (SettingsAction::PreviewPersonalColor(hue), None) => {
                self.lighting.set_preview_hue(Some(hue));
                None
            }
            (SettingsAction::SetBrightness(raw), None) => {
                Some(HeadlightPreset::from_wire_id(raw).is_some_and(|preset| {
                    let changed = p.apply_headlight_preset(preset);
                    self.lighting.set_local_headlight(p.headlight_brightness);
                    changed
                }))
            }
            (SettingsAction::SetBarEffect(raw), None) => {
                Some(Effect::from_wire_id(raw).is_some_and(|effect| {
                    let changed = p.apply_bar_effect(effect);
                    self.lighting.set_preview_effect(None);
                    changed
                }))
            }
            // The protocol decoder has already limited this operand to the four stops.
            (SettingsAction::SetDutyAlarm(pct), None) => Some(
                DutyAlertThreshold::try_new(pct)
                    .is_some_and(|threshold| p.apply_duty_alarm(threshold)),
            ),
            (SettingsAction::SetPersonalColor(hue), None) => {
                let changed = p.apply_personal_color_hue(hue);
                self.lighting.set_preview_hue(None);
                Some(changed)
            }
            (SettingsAction::SetIdleTimeout(on), None) => Some(p.apply_idle_timeout(on)),
            (SettingsAction::SetLights(on), None) => {
                self.lighting.trigger_toggle_flash(on);
                Some(p.apply_lights_enabled(on))
            }
            (SettingsAction::SetSound(on), None) => Some(p.apply_sound_enabled(on)),
        };
        self.idle.pause_for_config();
        let Some(changed) = changed else {
            return SettingsActionOutcome::Immediate(SettingsStatus::Ok);
        };
        if changed || self.store.is_dirty() {
            self.store.mark_dirty();
        }
        SettingsActionOutcome::Saved(self.store.flush_now(platform))
    }
}
