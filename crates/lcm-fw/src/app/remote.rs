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
            pref_flags: prefs.flags & settings::PREF_FLAGS_MASK,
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
        if action == SettingsAction::Get {
            return SettingsActionOutcome::Immediate(SettingsStatus::Ok);
        }
        if let Some(status) = denial {
            self.lighting.clear_previews();
            return SettingsActionOutcome::Immediate(status);
        }
        use lcm_core::prefs::Preferences;
        self.idle.pause_for_config();
        let p = &mut self.store.prefs;
        let changed = match action {
            SettingsAction::Get => return SettingsActionOutcome::Immediate(SettingsStatus::Ok),
            SettingsAction::PreviewBarEffect(opt) => {
                match opt.and_then(Effect::from_wire_id) {
                    Some(effect) => self.lighting.set_preview_effect(Some(effect)),
                    None => self.lighting.clear_previews(),
                }
                return SettingsActionOutcome::Immediate(SettingsStatus::Ok);
            }
            SettingsAction::PreviewPersonalColor(hue) => {
                self.lighting.set_preview_hue(Some(hue));
                return SettingsActionOutcome::Immediate(SettingsStatus::Ok);
            }
            SettingsAction::SetBrightness(raw) => {
                if let Some(preset) = HeadlightPreset::from_wire_id(raw) {
                    let pct = preset.percent();
                    let diff = p.headlight_preset != preset || p.headlight_brightness != pct;
                    p.apply_headlight_preset(preset);
                    self.lighting.set_local_headlight(pct);
                    diff
                } else {
                    false
                }
            }
            SettingsAction::SetBarEffect(raw) => {
                if let Some(effect) = Effect::from_wire_id(raw) {
                    let old_idle = p.animation(AnimSlot::Idle);
                    let old_ride = p.animation(AnimSlot::Ride);
                    let old_flags = p.flags;
                    p.apply_bar_effect(effect);
                    self.lighting.set_preview_effect(None);
                    p.animation(AnimSlot::Idle) != old_idle
                        || p.animation(AnimSlot::Ride) != old_ride
                        || p.flags != old_flags
                } else {
                    false
                }
            }
            SettingsAction::SetDutyAlarm(pct) => {
                if let Some(threshold) = DutyAlertThreshold::try_new(pct) {
                    let diff = p.duty_alert_pct != threshold || !p.enable_duty_alerts();
                    p.apply_duty_alarm(threshold);
                    diff
                } else {
                    false
                }
            }
            SettingsAction::SetPersonalColor(hue) => {
                let diff = p.personal_color_hue != hue;
                p.personal_color_hue = hue;
                self.lighting.set_preview_hue(None);
                diff
            }
            SettingsAction::SetIdleTimeout(on)
            | SettingsAction::SetLights(on)
            | SettingsAction::SetSound(on) => {
                let mask = match action {
                    SettingsAction::SetIdleTimeout(_) => Preferences::FLAG_IDLE_TIMEOUT,
                    SettingsAction::SetLights(_) => {
                        self.lighting.trigger_toggle_flash(on);
                        Preferences::FLAG_HEADLIGHTS | Preferences::FLAG_STATUS_LEDS
                    }
                    _ => Preferences::FLAG_BEEP,
                };
                let next = if on { p.flags | mask } else { p.flags & !mask };
                let diff = next != p.flags;
                p.flags = next;
                diff
            }
        };
        if changed || self.store.is_dirty() {
            self.store.mark_dirty();
        }
        SettingsActionOutcome::Saved(self.store.flush_now(platform))
    }
}
