//! Remote settings requests, guarded edits and readback for the Update Bridge.

use super::{App, Platform};
use lcm_core::{
    anim::Effect,
    prefs::{AnimSlot, DutyAlertThreshold, HeadlightPreset},
};
use lcm_protocol::settings::{
    self, GUARD_CAN_WRITE, GUARD_FAULT_ACTIVE, GUARD_LOCKED, GUARD_MENU_ACTIVE, GUARD_PADS_ACTIVE,
    GUARD_PREFS_SAVED, GUARD_STATIONARY, GUARD_TELEMETRY_FRESH, SettingsAction, SettingsRequest,
    SettingsResponse, SettingsSnapshot, SettingsStatus,
};

/// Queued remote settings response capturing the authoritative guard byte
/// computed when the request was handled.
#[derive(Clone, Copy)]
pub(super) struct PendingSettings {
    seq: u8,
    status: SettingsStatus,
    guard_flags: u8,
}

impl App {
    /// Encode a queued remote settings response, clearing the pending slot and
    /// preparing for the bridge's selective VESC telemetry reply.
    pub fn take_settings_reply_into(
        &mut self,
        out: &mut [u8; settings::RESPONSE_FRAME_LEN],
    ) -> Option<usize> {
        let pending = self.pending_settings.take()?;
        let response = SettingsResponse {
            seq: pending.seq,
            status: pending.status,
            snapshot: self.settings_snapshot(pending.guard_flags),
        };
        if !settings::encode_response_validated_into(response, out) {
            return None;
        }
        self.telemetry.prepare_settings_reply_poll();
        Some(settings::RESPONSE_FRAME_LEN)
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
        let fresh = self.telemetry.is_fresh();
        let stationary = self.telemetry.is_stationary_for_settings();
        let input = self.telemetry.fresh_input();
        let locked = input.locked();
        let pads_active = input.pads() != lcm_core::FootpadState::None;
        let menu_active = self.menu.is_active();
        let fault_active = input.fault();
        let mut flags = 0u8;
        if fresh {
            flags |= GUARD_TELEMETRY_FRESH;
        }
        if stationary {
            flags |= GUARD_STATIONARY;
        }
        if locked {
            flags |= GUARD_LOCKED;
        }
        if pads_active {
            flags |= GUARD_PADS_ACTIVE;
        }
        if menu_active {
            flags |= GUARD_MENU_ACTIVE;
        }
        if fault_active {
            flags |= GUARD_FAULT_ACTIVE;
        }
        if !self.store.is_dirty() {
            flags |= GUARD_PREFS_SAVED;
        }
        let denial = if !fresh {
            Some(SettingsStatus::StaleTelemetry)
        } else if locked {
            Some(SettingsStatus::Locked)
        } else if fault_active {
            Some(SettingsStatus::FaultActive)
        } else if !stationary {
            Some(SettingsStatus::NotStationary)
        } else if pads_active {
            Some(SettingsStatus::PadsActive)
        } else if menu_active {
            Some(SettingsStatus::MenuActive)
        } else {
            flags |= GUARD_CAN_WRITE;
            None
        };
        (flags, denial)
    }

    fn settings_snapshot(&self, guard_flags: u8) -> SettingsSnapshot {
        let prefs = &self.store.prefs;
        SettingsSnapshot {
            guard_flags,
            pref_flags: prefs.flags & settings::PREF_FLAGS_MASK,
            headlight_preset: prefs.headlight_preset.id(),
            headlight_brightness: prefs.headlight_brightness.get(),
            idle_effect: prefs.animation(AnimSlot::Idle).id(),
            ride_effect: prefs.animation(AnimSlot::Ride).id(),
            duty_alert_pct: prefs.duty_alert_pct.get(),
            personal_color_hue: prefs.personal_color_hue,
        }
    }

    #[inline(never)]
    pub(super) fn handle_settings_request<P: Platform>(
        &mut self,
        req: SettingsRequest,
        platform: &mut P,
    ) {
        let (mut guard_flags, denial) = self.settings_write_gate();
        let status = self.apply_settings_action(req.action, denial, &mut guard_flags, platform);
        self.pending_settings = Some(PendingSettings {
            seq: req.seq,
            status,
            guard_flags,
        });
    }

    fn apply_settings_action<P: Platform>(
        &mut self,
        action: SettingsAction,
        denial: Option<SettingsStatus>,
        guard_flags: &mut u8,
        platform: &mut P,
    ) -> SettingsStatus {
        if action == SettingsAction::Get {
            return SettingsStatus::Ok;
        }
        if let Some(status) = denial {
            self.lighting.clear_previews();
            return status;
        }
        self.idle.pause_for_config();
        match action {
            SettingsAction::Get => return SettingsStatus::Ok,
            SettingsAction::PreviewBarEffect(opt) => {
                match opt {
                    Some(raw) => {
                        let Some(effect) = Effect::from_wire_id(raw) else {
                            return SettingsStatus::InvalidValue;
                        };
                        self.lighting.set_preview_effect(Some(effect));
                    }
                    None => self.lighting.clear_previews(),
                }
                return SettingsStatus::Ok;
            }
            SettingsAction::PreviewPersonalColor(hue) => {
                self.lighting.set_preview_hue(Some(hue));
                return SettingsStatus::Ok;
            }
            _ => {}
        }
        use lcm_core::prefs::Preferences;
        let changed = match action {
            SettingsAction::Get
            | SettingsAction::PreviewBarEffect(_)
            | SettingsAction::PreviewPersonalColor(_) => return SettingsStatus::Ok,
            SettingsAction::SetBrightness(raw) => {
                let Some(preset) = HeadlightPreset::from_wire_id(raw) else {
                    return SettingsStatus::InvalidValue;
                };
                let pct = preset.percent();
                let p = &mut self.store.prefs;
                let changed = p.headlight_preset != preset || p.headlight_brightness != pct;
                p.headlight_preset = preset;
                p.headlight_brightness = pct;
                self.lighting.set_local_headlight(pct);
                changed
            }
            SettingsAction::SetBarEffect(raw) => {
                let Some(effect) = Effect::from_wire_id(raw) else {
                    return SettingsStatus::InvalidValue;
                };
                let p = &mut self.store.prefs;
                let ride = if effect == Effect::Battery {
                    Effect::Rainbow
                } else {
                    effect
                };
                let on = effect != Effect::Off;
                let changed = p.animations[1] != effect
                    || p.animations[2] != ride
                    || p.enable_status_leds() != on;
                p.animations[1] = effect;
                p.animations[2] = ride;
                p.set_flag(Preferences::FLAG_STATUS_LEDS, on);
                self.lighting.set_preview_effect(None);
                changed
            }
            SettingsAction::SetDutyAlarm(pct) => {
                let Some(threshold) = DutyAlertThreshold::try_new(pct) else {
                    return SettingsStatus::InvalidValue;
                };
                let p = &mut self.store.prefs;
                let changed = p.duty_alert_pct != threshold || !p.enable_duty_alerts();
                p.duty_alert_pct = threshold;
                p.set_flag(Preferences::FLAG_DUTY_ALERTS, true);
                changed
            }
            SettingsAction::SetPersonalColor(hue) => {
                let p = &mut self.store.prefs;
                let changed = p.personal_color_hue != hue;
                p.personal_color_hue = hue;
                self.lighting.set_preview_hue(None);
                changed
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
                let p = &mut self.store.prefs;
                let next = if on { p.flags | mask } else { p.flags & !mask };
                let changed = next != p.flags;
                p.flags = next;
                changed
            }
        };
        if changed || self.store.is_dirty() {
            self.store.mark_dirty();
        }
        if self.store.flush_now(platform) {
            *guard_flags |= GUARD_PREFS_SAVED;
            SettingsStatus::Ok
        } else {
            *guard_flags &= !GUARD_PREFS_SAVED;
            SettingsStatus::SaveFailed
        }
    }
}
