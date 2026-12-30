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

impl App {
    /// Encode a queued remote settings response, clearing the pending slot and
    /// preparing for the bridge's selective VESC telemetry reply.
    pub fn take_settings_reply_into(
        &mut self,
        out: &mut [u8; settings::RESPONSE_FRAME_LEN],
    ) -> Option<usize> {
        let (seq, status) = self.pending_settings.take()?;
        let response = SettingsResponse {
            seq,
            status,
            snapshot: self.settings_snapshot(),
        };
        if !settings::encode_response_into(response, out) {
            return None;
        }
        self.telemetry.prepare_settings_reply_poll();
        Some(settings::RESPONSE_FRAME_LEN)
    }

    pub(super) fn queue_settings_reply(&mut self, seq: u8, status: SettingsStatus) {
        self.pending_settings = Some((seq, status));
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

    fn settings_snapshot(&self) -> SettingsSnapshot {
        let (guard_flags, _) = self.settings_write_gate();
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
        if req.action == SettingsAction::Get {
            self.queue_settings_reply(req.seq, SettingsStatus::Ok);
            return;
        }
        if let (_, Some(denial)) = self.settings_write_gate() {
            self.lighting.clear_previews();
            self.queue_settings_reply(req.seq, denial);
            return;
        }
        self.idle.pause_for_config();
        let prev = self.store.prefs;
        match req.action {
            SettingsAction::Get => {}
            SettingsAction::PreviewBarEffect(opt) => {
                match opt {
                    Some(raw) => {
                        let Some(effect) = Effect::from_wire_id(raw) else {
                            self.queue_settings_reply(req.seq, SettingsStatus::InvalidValue);
                            return;
                        };
                        self.lighting.set_preview_effect(Some(effect));
                    }
                    None => self.lighting.clear_previews(),
                }
                self.queue_settings_reply(req.seq, SettingsStatus::Ok);
                return;
            }
            SettingsAction::PreviewPersonalColor(hue) => {
                self.lighting.set_preview_hue(Some(hue));
                self.queue_settings_reply(req.seq, SettingsStatus::Ok);
                return;
            }
            SettingsAction::SetBrightness(raw) => {
                let Some(preset) = HeadlightPreset::from_wire_id(raw) else {
                    self.queue_settings_reply(req.seq, SettingsStatus::InvalidValue);
                    return;
                };
                self.store.prefs.apply_headlight_preset(preset);
                self.lighting
                    .set_local_headlight(self.store.prefs.headlight_brightness);
            }
            SettingsAction::SetBarEffect(raw) => {
                let Some(effect) = Effect::from_wire_id(raw) else {
                    self.queue_settings_reply(req.seq, SettingsStatus::InvalidValue);
                    return;
                };
                self.store.prefs.apply_bar_effect(effect);
                self.lighting.set_preview_effect(None);
            }
            SettingsAction::SetDutyAlarm(pct) => {
                let Some(threshold) = DutyAlertThreshold::try_new(pct) else {
                    self.queue_settings_reply(req.seq, SettingsStatus::InvalidValue);
                    return;
                };
                self.store.prefs.apply_duty_alarm(threshold);
            }
            SettingsAction::SetIdleTimeout(on) => {
                self.store.prefs.apply_idle_timeout(on);
            }
            SettingsAction::SetLights(on) => {
                self.store.prefs.apply_lights_enabled(on);
                self.lighting.trigger_toggle_flash(on);
            }
            SettingsAction::SetSound(on) => {
                self.store.prefs.apply_sound_enabled(on);
            }
            SettingsAction::SetPersonalColor(hue) => {
                self.store.prefs.personal_color_hue = hue;
                self.lighting.set_preview_hue(None);
            }
        }
        if self.store.prefs != prev || self.store.is_dirty() {
            self.store.mark_dirty();
        }
        let saved = self.store.flush_now(platform);
        self.queue_settings_reply(
            req.seq,
            if saved {
                SettingsStatus::Ok
            } else {
                SettingsStatus::SaveFailed
            },
        );
    }
}
